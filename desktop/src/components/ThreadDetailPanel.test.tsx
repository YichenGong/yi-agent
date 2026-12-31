/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { ThreadDetailPanel } from "./ThreadDetailPanel";
import { useWorkspaceTabs } from "../hooks/useWorkspaceTabs";
import type { RpcCall } from "../lib/rpcCall";
import type { ProcessInfo, ThreadFsEntry, ThreadFsListResult } from "../lib/protocol";
import {
  PANEL_WIDTH_STORAGE_KEY,
  DEFAULT_PANEL_WIDTH,
} from "../lib/panelWidth";
import { FILE_TREE_WIDTH_STORAGE_KEY } from "../lib/fileTreeWidth";
import { createRef, type ComponentProps } from "react";
import type { LivePreviewPanelProps } from "./LivePreviewPanel";
import type { ThreadTelemetrySnapshot } from "../lib/inferenceTelemetry";
import type { SideSession } from "../hooks/useSideSession";
import type { SideChatPanelProps } from "./SideChatPanel";
import { setActiveLocale } from "../lib/i18n";

// MarkdownText 通过 opener 打开外链；FileTabView 的兜底卡片引用 revealItemInDir。
// 静态 import 在模块顶层被解析，这里统一给出无毒桩。
vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn(async () => {}),
  revealItemInDir: vi.fn(async () => {}),
}));

// FileTabView 静态导入 PdfFileView → pdfjs-dist 与其 `?url` worker；本用例集不测
// PDF 渲染，但模块加载需要两条解析成功（与 FileTabView.test.tsx 同一口径）。
const pdfMock = vi.hoisted(() => ({
  getDocument: vi.fn(),
  GlobalWorkerOptions: { workerSrc: "" },
}));
vi.mock("pdfjs-dist", () => pdfMock);
vi.mock("pdfjs-dist/build/pdf.worker.min.mjs?url", () => ({
  default: "test-pdf-worker-url",
}));

beforeEach(() => {
  localStorage.clear();
  pdfMock.getDocument.mockReset();
});

afterEach(() => {
  cleanup();
  localStorage.clear();
  setActiveLocale("zh-CN");
});

// `SubagentTrace` no longer carries its own close button (the panel owns the
// frame and the close action), so its props have no `onClose`.
const traceProps = {
  identityKey: '["local",0,"t1","task-1"]',
  taskId: "task-1",
  row: null,
  parent: null,
  children: [],
  subscription: {
    owner: null,
    phase: "ready" as const,
    rows: [
      {
        eventId: 1,
        taskId: "task-1",
        kind: "assistant_text",
        payloadJson: JSON.stringify({ type: "assistant_text", text: "first line" }),
      },
    ],
    error: null,
    disconnected: false,
    waitingForPriorRequest: false,
  },
  actions: {
    draft: "",
    draftRevision: 0,
    messagePending: false,
    previewPending: false,
    confirmPending: false,
    confirmation: null,
    error: null,
    notice: null,
  },
  onDrill: () => {},
  onBack: () => {},
  onRetry: () => {},
  onDraftChange: () => {},
  onSend: async () => {},
  onPreview: async () => {},
  onConfirm: async () => {},
  onDismiss: () => {},
};

const processProps = {
  processes: [
    {
      process_id: "proc_1",
      name: "dev",
      pid: 4242,
      command: "npm run dev",
      cwd: "/w",
      status: { state: "running" },
      ready: false,
      on_exit: "kill" as const,
      exit_code: null,
      elapsed_sec: 1.5,
    },
  ] as ProcessInfo[],
  selectedProcessId: null as string | null,
  onOpenProcess: () => {},
  onCloseProcess: () => {},
  output: null as { stdout: string; stderr: string; truncated: boolean } | null,
  onKill: async () => {},
};

// ---- fake thread/fs backend -------------------------------------------------

interface CallLog {
  method: string;
  params: Record<string, unknown>;
}

type Handler = (params: Record<string, unknown>) => unknown | Promise<unknown>;

function fsRpcError(data: Record<string, unknown>, message = "thread fs error"): Error {
  return Object.assign(new Error(message), { data });
}

function makeBackend(
  handlers: {
    dirs?: Record<string, ThreadFsEntry[]>;
    readText?: Handler;
    writeText?: Handler;
    root?: string;
  } = {},
): { call: RpcCall; calls: CallLog[] } {
  const calls: CallLog[] = [];
  const root = handlers.root ?? "/Users/me/project";
  const call = (async <T,>(method: string, params: unknown): Promise<T> => {
    const record = (params ?? {}) as Record<string, unknown>;
    calls.push({ method, params: record });
    if (method === "thread/fs/list") {
      const path = typeof record.path === "string" ? record.path : "";
      const result: ThreadFsListResult = {
        root,
        path,
        entries: handlers.dirs?.[path] ?? [],
      };
      return result as unknown as T;
    }
    if (method === "thread/fs/readText") {
      if (handlers.readText) return (await handlers.readText(record)) as T;
      const path = String(record.path ?? "");
      const content = "# Hello\n\nBody text";
      return {
        path,
        content,
        size: new TextEncoder().encode(content).length,
        modifiedMs: 1000,
      } as unknown as T;
    }
    if (method === "thread/fs/writeText") {
      if (handlers.writeText) return (await handlers.writeText(record)) as T;
      const content = String(record.content ?? "");
      return {
        path: String(record.path ?? ""),
        size: new TextEncoder().encode(content).length,
        modifiedMs: 2000,
      } as unknown as T;
    }
    if (method === "thread/fs/delete") {
      const path = String(record.path ?? "");
      // 模拟磁盘删除：从内存目录表剔掉该条目，并清掉目录子树（目录删除时）。
      const dirs = handlers.dirs ?? {};
      let isDir = false;
      for (const [dir, entries] of Object.entries(dirs)) {
        const hit = entries.find((e) => e.path === path);
        if (hit) {
          isDir = hit.isDir;
          dirs[dir] = entries.filter((e) => e.path !== path);
        }
      }
      if (isDir) {
        for (const dir of Object.keys(dirs)) {
          if (dir === path || dir.startsWith(`${path}/`)) delete dirs[dir];
        }
      }
      return { deleted: true, path, isDir } as unknown as T;
    }
    throw new Error(`unexpected method ${method}`);
  }) as RpcCall;
  return { call, calls };
}

function callsOf(calls: CallLog[], method: string): CallLog[] {
  return calls.filter((entry) => entry.method === method);
}

const GUIDE_CONTENT = "# Hello\n\nBody text";

function guideEntry(): ThreadFsEntry {
  return {
    name: "guide.md",
    path: "docs/guide.md",
    isDir: false,
    size: new TextEncoder().encode(GUIDE_CONTENT).length,
    modifiedMs: 1000,
  };
}

function guideBackend(writeText?: Handler) {
  return makeBackend({
    dirs: { "": [guideEntry()] },
    readText: (params) => ({
      path: String(params.path),
      content: GUIDE_CONTENT,
      size: new TextEncoder().encode(GUIDE_CONTENT).length,
      modifiedMs: 1000,
    }),
    writeText,
  });
}

const README_CONTENT = "# Readme\n\nOther text";

function readmeEntry(): ThreadFsEntry {
  return {
    name: "README.md",
    path: "README.md",
    isDir: false,
    size: new TextEncoder().encode(README_CONTENT).length,
    modifiedMs: 1000,
  };
}

/** 根目录同时列出 `docs/guide.md` 与 `README.md`，用于验证「非当前 dirty 标签」。 */
function twoFileBackend(writeText?: Handler) {
  return makeBackend({
    dirs: { "": [guideEntry(), readmeEntry()] },
    readText: (params) => {
      const path = String(params.path);
      const content = path === "README.md" ? README_CONTENT : GUIDE_CONTENT;
      return {
        path,
        content,
        size: new TextEncoder().encode(content).length,
        modifiedMs: 1000,
      };
    },
    writeText,
  });
}

/**
 * 未传 `call` 时的兜底后端：放在模块级保持身份稳定（每次渲染都 `makeBackend()`
 * 会让 `call` 引用一直变，未来按 `call` 做 memo 的代码会被迫失效）。
 */
const fallbackCall: RpcCall = makeBackend().call;

// ---- preview fixtures -------------------------------------------------------

const previewState = {
  url: "http://localhost:5173",
  setUrl: () => {},
  detectedUrls: [],
  reloadNonce: 0,
  reload: () => {},
  viewport: "auto" as const,
  setViewport: () => {},
  demoWide: false,
  toggleDemoWide: () => {},
  autoReload: false,
  toggleAutoReload: vi.fn(),
  steps: [],
  checkoutStep: null,
  playing: false,
  play: () => {},
  pause: () => {},
  intervalMs: 1500 as const,
  setIntervalMs: () => {},
  hotReloadToast: null,
  refreshTimeline: async () => {},
  checkout: async () => {},
  toggleSkipped: async () => {},
  onSnapshotAdded: () => {},
  loading: false,
  error: null,
};

const previewProps: LivePreviewPanelProps & { threadId: string } = {
  threadId: "t1",
  state: previewState,
  processes: [],
};

const snapshot: ThreadTelemetrySnapshot = {
  phase: "decode",
  model: "claude-x",
  prefillTokPerSec: 3200,
  decodeTokPerSec: 184,
  liveTokPerSec: 184,
  turnAvgTokPerSec: 176,
  peakTokPerSec: 210,
  lastTtftMs: 320,
  lastOutputTokens: 512,
  lastEstimated: false,
  prefillMs: 320,
  decodeMs: 2780,
  toolMs: 900,
  samples: [],
  calls: [],
  waterfall: [],
};

// ---- harness ----------------------------------------------------------------

interface HarnessOverrides {
  hookThreadId?: string;
  threadId?: string;
  workspaceRoot?: string | null;
  call?: RpcCall;
  onClose?: () => void;
  railRows?: ComponentProps<typeof ThreadDetailPanel>["railRows"];
  activeCount?: number;
  selectedTaskId?: string | null;
  onOpenTask?: (taskId: string) => void;
  traceProps?: ComponentProps<typeof ThreadDetailPanel>["traceProps"];
  processProps?: ComponentProps<typeof ThreadDetailPanel>["processProps"];
  isMobile?: boolean;
  effectiveWidth?: number;
  inferenceTelemetryEnabled?: boolean;
  inferenceProps?: { snapshot: ThreadTelemetrySnapshot };
  livePreviewEnabled?: boolean;
  previewProps?: LivePreviewPanelProps & { threadId: string };
  sideChatEnabled?: boolean;
  sideChatProps?: Omit<SideChatPanelProps, "active">;
  onOpenSideChat?: () => void;
  onCloseSideChat?: () => void;
  mainDropTargetRef?: ComponentProps<typeof ThreadDetailPanel>["mainDropTargetRef"];
  onMainSessionDragOverChange?: ComponentProps<
    typeof ThreadDetailPanel
  >["onMainSessionDragOverChange"];
  onDropToMainSession?: ComponentProps<typeof ThreadDetailPanel>["onDropToMainSession"];
}

function PanelHarness({
  hookThreadId = "t1",
  threadId,
  workspaceRoot,
  call,
  onClose = () => {},
  railRows = [],
  activeCount = 0,
  selectedTaskId = null,
  onOpenTask = () => {},
  traceProps: trace = null,
  processProps: proc = processProps,
  isMobile = false,
  effectiveWidth,
  inferenceTelemetryEnabled = false,
  inferenceProps: inf,
  livePreviewEnabled = false,
  previewProps: preview,
  sideChatEnabled = false,
  sideChatProps: sideProps,
  onOpenSideChat,
  onCloseSideChat,
  mainDropTargetRef,
  onMainSessionDragOverChange,
  onDropToMainSession,
}: HarnessOverrides) {
  const workspaceTabs = useWorkspaceTabs(hookThreadId);
  const resolvedCall = call ?? fallbackCall;
  return (
    <ThreadDetailPanel
      workspaceTabs={workspaceTabs}
      threadId={threadId ?? hookThreadId}
      workspaceRoot={workspaceRoot}
      call={resolvedCall}
      onClose={onClose}
      railRows={railRows}
      activeCount={activeCount}
      selectedTaskId={selectedTaskId}
      onOpenTask={onOpenTask}
      traceProps={trace}
      processProps={proc}
      isMobile={isMobile}
      effectiveWidth={effectiveWidth}
      inferenceTelemetryEnabled={inferenceTelemetryEnabled}
      inferenceProps={inf}
      livePreviewEnabled={livePreviewEnabled}
      previewProps={preview}
      sideChatEnabled={sideChatEnabled}
      sideChatProps={sideProps}
      onOpenSideChat={onOpenSideChat}
      onCloseSideChat={onCloseSideChat}
      mainDropTargetRef={mainDropTargetRef}
      onMainSessionDragOverChange={onMainSessionDragOverChange}
      onDropToMainSession={onDropToMainSession}
    />
  );
}

function renderPanel(overrides: HarnessOverrides = {}) {
  const onClose = overrides.onClose ?? vi.fn();
  const view = render(<PanelHarness {...overrides} onClose={onClose} />);
  return { ...view, onClose, overrides };
}

/** 按 `data-workspace-card` 定位启动器卡片。 */
function card(kind: string): HTMLButtonElement {
  const node = document.querySelector<HTMLButtonElement>(
    `[data-workspace-card="${kind}"]`,
  );
  if (!node) throw new Error(`card ${kind} not rendered`);
  return node;
}

function queryCard(kind: string): HTMLButtonElement | null {
  return document.querySelector<HTMLButtonElement>(`[data-workspace-card="${kind}"]`);
}

/** 标签 wrapper（`data-workspace-tab`）以及其中的关闭按钮。 */
function tabWrapper(tab: HTMLElement): HTMLElement {
  const wrapper = tab.closest("[data-workspace-tab]");
  if (!wrapper) throw new Error("tab wrapper not found");
  return wrapper as HTMLElement;
}

function tabId(tab: HTMLElement): string {
  return tabWrapper(tab).getAttribute("data-workspace-tab") ?? "";
}

function closeButton(tab: HTMLElement): HTMLButtonElement {
  const button = tabWrapper(tab).querySelector<HTMLButtonElement>("[data-tab-close]");
  if (!button) throw new Error("tab close button not found");
  return button;
}

function sectionEl(): HTMLElement {
  return document.querySelector<HTMLElement>('[aria-label="会话详情"]')!;
}

function sectionWidth(): string {
  return sectionEl().style.width;
}

/** 从启动器打开「文件」标签，并点开 `docs/guide.md` 文件标签。 */
async function openGuideFile(): Promise<void> {
  fireEvent.click(card("files"));
  await waitFor(() =>
    expect(document.querySelector('[data-fs-path="docs/guide.md"]')).not.toBeNull(),
  );
  fireEvent.click(document.querySelector('[data-fs-path="docs/guide.md"]')!);
  await waitFor(() =>
    expect(screen.getByRole("heading", { level: 1, name: "Hello" })).toBeTruthy(),
  );
}

/** 在已打开的 guide 文件标签里切到源码模式并改一笔，直到标签出现 dirty 点。 */
async function makeGuideDirty(next = "# Hello\n\nEdited"): Promise<HTMLTextAreaElement> {
  fireEvent.click(screen.getByRole("button", { name: "源码" }));
  const textarea = screen.getByRole("textbox", { name: "源码" }) as HTMLTextAreaElement;
  expect(textarea.value).toBe(GUIDE_CONTENT);
  fireEvent.change(textarea, { target: { value: next } });
  await waitFor(() =>
    expect(
      tabWrapper(screen.getByRole("tab", { name: "guide.md" })).querySelector(
        "[data-dirty-dot]",
      ),
    ).not.toBeNull(),
  );
  return textarea;
}

const railRow = (taskId: string, state: string) => ({
  taskId,
  objective: `任务 ${taskId}`,
  state,
  lastStep: null,
  finished: state === "completed",
  parentTaskId: null,
  usage: { inputTokens: 0, outputTokens: 0, cacheReadTokens: 0 },
  subagentRole: null,
  model: null,
});

const proc = (id: string, state: string): ProcessInfo => ({
  process_id: id,
  name: id,
  pid: 1000,
  command: `run ${id}`,
  cwd: "/w",
  status: { state } as ProcessInfo["status"],
  ready: false,
  on_exit: "kill",
  exit_code: null,
  elapsed_sec: 1,
});

describe("ThreadDetailPanel workspace", () => {
  // ---- 1. 初始启动器与门控 ------------------------------------------------

  it("renders the New Tab launcher on first open with only the ungated cards", () => {
    renderPanel();
    expect(screen.getByRole("heading", { name: "工作区" })).toBeTruthy();
    expect(screen.getByText("选择要打开的功能视图")).toBeTruthy();

    expect(card("files")).toBeTruthy();
    expect(card("subagents")).toBeTruthy();
    expect(card("processes")).toBeTruthy();
    expect(queryCard("diff")).toBeNull();
    expect(queryCard("inference")).toBeNull();
    expect(queryCard("preview")).toBeNull();

    const tabs = screen.getAllByRole("tab");
    expect(tabs).toHaveLength(1);
    expect(tabs[0]).toBe(screen.getByRole("tab", { name: "新标签页" }));
    expect(tabs[0].getAttribute("aria-selected")).toBe("true");
  });

  it("shows the gated cards only when their flags are on", () => {
    renderPanel({ inferenceTelemetryEnabled: true, livePreviewEnabled: true });
    expect(card("inference")).toBeTruthy();
    expect(card("preview")).toBeTruthy();
  });

  // ---- 2. 卡片导航与多标签 ------------------------------------------------

  it("opens Files from a card, opens a new launcher tab with +, then opens Subagents alongside Files", async () => {
    const backend = makeBackend();
    renderPanel({ call: backend.call });

    fireEvent.click(card("files"));
    await waitFor(() =>
      expect(callsOf(backend.calls, "thread/fs/list")).toHaveLength(1),
    );
    expect(callsOf(backend.calls, "thread/fs/list")[0].params).toMatchObject({
      threadId: "t1",
      path: "",
      includeHidden: true,
    });
    expect(screen.getByRole("searchbox", { name: "过滤文件名…" })).toBeTruthy();
    // 启动器被原地替换成 Files 标签。
    expect(screen.queryByRole("heading", { name: "工作区" })).toBeNull();
    expect(screen.getByRole("tab", { name: "文件" }).getAttribute("aria-selected")).toBe(
      "true",
    );

    fireEvent.click(screen.getByRole("button", { name: "新建标签页" }));
    expect(screen.getByRole("heading", { name: "工作区" })).toBeTruthy();
    expect(screen.getAllByRole("tab")).toHaveLength(2);
    const filesTab = screen.getByRole("tab", { name: "文件" });
    const newTab = screen.getByRole("tab", { name: "新标签页" });
    expect(filesTab.getAttribute("aria-selected")).toBe("false");
    expect(newTab.getAttribute("aria-selected")).toBe("true");

    fireEvent.click(card("subagents"));
    expect(screen.getAllByRole("tab")).toHaveLength(2);
    expect(screen.getByRole("tab", { name: "文件" })).toBeTruthy();
    expect(
      screen.getByRole("tab", { name: /子 agent/ }).getAttribute("aria-selected"),
    ).toBe("true");
    expect(screen.getByText("暂无子 agent")).toBeTruthy();
  });

  // ---- 3. 从文件树打开文件、关闭回退 ---------------------------------------

  it("opens a file from the explorer as a preview file tab and returns to the launcher after closing all tabs", async () => {
    const backend = guideBackend();
    renderPanel({ call: backend.call });

    await openGuideFile();

    const guideTab = screen.getByRole("tab", { name: "guide.md" });
    expect(guideTab.getAttribute("title")).toBe("docs/guide.md");
    expect(guideTab.getAttribute("aria-selected")).toBe("true");
    // 「文件」标签原地转成文件标签（单击预览），顶部不留冗余的「文件」标签。
    expect(screen.queryByRole("tab", { name: "文件" })).toBeNull();
    expect(guideTab.getAttribute("data-tab-preview")).toBe("true");
    // 标签图标按扩展名派生 markdown 字形。
    expect(guideTab.querySelector('[data-icon-kind="markdown"]')).not.toBeNull();
    expect(callsOf(backend.calls, "thread/fs/readText")).toHaveLength(1);
    expect(callsOf(backend.calls, "thread/fs/readText")[0].params).toEqual({
      threadId: "t1",
      path: "docs/guide.md",
    });

    // 文件标签不 dirty：直接关。关掉最后一个标签 → 替换成新的新标签页启动器。
    fireEvent.click(closeButton(guideTab));
    expect(screen.queryByRole("tab", { name: "guide.md" })).toBeNull();
    expect(screen.getAllByRole("tab")).toHaveLength(1);
    expect(screen.getByRole("tab", { name: "新标签页" })).toBeTruthy();
    expect(screen.getByRole("heading", { name: "工作区" })).toBeTruthy();
  });

  // ---- 3b. Files 标签保活 ---------------------------------------------------

  describe("Files tab keep-alive", () => {
    it("切到文件标签再切到别的标签时保留目录树状态，且不重复列举", async () => {
      const backend = makeBackend({
        dirs: {
          "": [
            { name: "docs", path: "docs", isDir: true, size: 0, modifiedMs: 1 },
            readmeEntry(),
          ],
          docs: [
            { name: "guide.md", path: "docs/guide.md", isDir: false, size: 10, modifiedMs: 1 },
          ],
        },
        readText: (params) => ({
          path: String(params.path),
          content: "# Guide\n",
          size: 8,
          modifiedMs: 1,
        }),
      });
      renderPanel({ call: backend.call });

      fireEvent.click(card("files"));
      const docsRow = await waitFor(() => {
        const node = document.querySelector<HTMLElement>('[data-fs-path="docs"]');
        if (!node) throw new Error("docs row not rendered");
        return node;
      });
      fireEvent.click(docsRow);

      const guideRow = await waitFor(() => {
        const node = document.querySelector<HTMLElement>('[data-fs-path="docs/guide.md"]');
        if (!node) throw new Error("docs/guide.md row not rendered");
        return node;
      });

      const filterInput = screen.getByRole("searchbox") as HTMLInputElement;
      fireEvent.change(filterInput, { target: { value: "guide" } });
      expect(filterInput.value).toBe("guide");

      const listCountBeforeSwitch = callsOf(backend.calls, "thread/fs/list").length;

      fireEvent.click(guideRow);
      await waitFor(() =>
        expect(
          screen.getByRole("tab", { name: "guide.md" }).getAttribute("aria-selected"),
        ).toBe("true"),
      );

      // 打开文件后目录树在分栏右侧保持可见（保活宿主不 hidden）。
      const hostWhileOnFile = document.querySelector<HTMLElement>("[data-files-pane-host]");
      expect(hostWhileOnFile).not.toBeNull();
      expect(hostWhileOnFile!.className).not.toContain("hidden");
      expect((screen.getByRole("searchbox") as HTMLInputElement).value).toBe("guide");

      // 切到新标签页：宿主加 hidden 保活（状态不丢）。
      fireEvent.click(screen.getByRole("button", { name: "新建标签页" }));
      const hostWhileHidden = document.querySelector<HTMLElement>("[data-files-pane-host]");
      expect(hostWhileHidden).not.toBeNull();
      expect(hostWhileHidden!.className).toContain("hidden");

      fireEvent.click(screen.getByRole("tab", { name: "guide.md" }));
      await waitFor(() =>
        expect(
          screen.getByRole("tab", { name: "guide.md" }).getAttribute("aria-selected"),
        ).toBe("true"),
      );

      const hostAfterReturn = document.querySelector<HTMLElement>("[data-files-pane-host]");
      expect(hostAfterReturn).not.toBeNull();
      expect(hostAfterReturn!.className).not.toContain("hidden");
      expect(document.querySelector('[data-fs-path="docs/guide.md"]')).not.toBeNull();
      expect((screen.getByRole("searchbox") as HTMLInputElement).value).toBe("guide");
      expect(callsOf(backend.calls, "thread/fs/list")).toHaveLength(listCountBeforeSwitch);
    });

    it("关闭「文件」标签时卸载文件树，再次打开时重新挂载并列举根目录", async () => {
      const backend = makeBackend({ dirs: { "": [readmeEntry()] } });
      renderPanel({ call: backend.call });

      fireEvent.click(card("files"));
      await waitFor(() =>
        expect(document.querySelector('[data-fs-path="README.md"]')).not.toBeNull(),
      );
      expect(document.querySelector("[data-files-pane-host]")).not.toBeNull();
      expect(callsOf(backend.calls, "thread/fs/list")).toHaveLength(1);

      fireEvent.click(closeButton(screen.getByRole("tab", { name: "文件" })));

      await waitFor(() => expect(document.querySelector("[data-files-pane-host]")).toBeNull());

      fireEvent.click(card("files"));
      await waitFor(() => expect(callsOf(backend.calls, "thread/fs/list")).toHaveLength(2));
      expect(callsOf(backend.calls, "thread/fs/list")[1].params).toMatchObject({ path: "" });
    });
  });

  // ---- 4. dirty 关闭确认 ---------------------------------------------------

  it("guards closing a dirty file tab with Cancel / Discard / Save & close", async () => {
    const backend = guideBackend();
    renderPanel({ call: backend.call });
    await openGuideFile();
    await makeGuideDirty();

    const guideTab = screen.getByRole("tab", { name: "guide.md" });

    // Cancel：保留标签与草稿。
    fireEvent.click(closeButton(guideTab));
    let alert = document.querySelector<HTMLElement>("[data-unsaved-close]");
    expect(alert).not.toBeNull();
    expect(alert!.textContent).toContain("guide.md 有未保存的修改。");
    const buttons = within(alert!).getAllByRole("button");
    expect(buttons.map((b) => b.textContent)).toEqual([
      "保存并关闭",
      "放弃修改",
      "取消",
    ]);
    fireEvent.click(within(alert!).getByRole("button", { name: "取消" }));
    expect(document.querySelector("[data-unsaved-close]")).toBeNull();
    expect(screen.getByRole("tab", { name: "guide.md" })).toBeTruthy();
    expect((document.querySelector("textarea") as HTMLTextAreaElement).value).toBe(
      "# Hello\n\nEdited",
    );
    expect(
      tabWrapper(screen.getByRole("tab", { name: "guide.md" })).querySelector(
        "[data-dirty-dot]",
      ),
    ).not.toBeNull();

    // 再次关闭 → Discard：直接关闭，不写盘。
    fireEvent.click(closeButton(screen.getByRole("tab", { name: "guide.md" })));
    alert = document.querySelector<HTMLElement>("[data-unsaved-close]")!;
    fireEvent.click(within(alert).getByRole("button", { name: "放弃修改" }));
    expect(screen.queryByRole("tab", { name: "guide.md" })).toBeNull();
    expect(document.querySelector("[data-unsaved-close]")).toBeNull();
    expect(callsOf(backend.calls, "thread/fs/writeText")).toHaveLength(0);
  });

  it("Save & close writes with expectedModifiedMs and closes the tab on success", async () => {
    const backend = guideBackend();
    renderPanel({ call: backend.call });
    await openGuideFile();
    await makeGuideDirty();

    fireEvent.click(closeButton(screen.getByRole("tab", { name: "guide.md" })));
    const alert = document.querySelector<HTMLElement>("[data-unsaved-close]")!;
    fireEvent.click(within(alert).getByRole("button", { name: "保存并关闭" }));

    await waitFor(() =>
      expect(callsOf(backend.calls, "thread/fs/writeText")).toHaveLength(1),
    );
    expect(callsOf(backend.calls, "thread/fs/writeText")[0].params).toEqual({
      threadId: "t1",
      path: "docs/guide.md",
      content: "# Hello\n\nEdited",
      expectedModifiedMs: 1000,
    });
    await waitFor(() =>
      expect(screen.queryByRole("tab", { name: "guide.md" })).toBeNull(),
    );
    expect(document.querySelector("[data-unsaved-close]")).toBeNull();
    expect(screen.getByRole("tab", { name: "新标签页" }).getAttribute("aria-selected")).toBe(
      "true",
    );
  });

  it("Save & close keeps the tab open when the save reports a conflict", async () => {
    const backend = guideBackend(() => {
      throw fsRpcError({ code: "conflict", currentModifiedMs: 1500 }, "file changed");
    });
    renderPanel({ call: backend.call });
    await openGuideFile();
    await makeGuideDirty();

    fireEvent.click(closeButton(screen.getByRole("tab", { name: "guide.md" })));
    const alert = document.querySelector<HTMLElement>("[data-unsaved-close]")!;
    fireEvent.click(within(alert).getByRole("button", { name: "保存并关闭" }));

    await waitFor(() =>
      expect(document.querySelector("[data-conflict-banner]")).not.toBeNull(),
    );
    // 冲突后标签与确认条都还在（用户可继续「强制覆盖保存」/「加载最新内容」）。
    expect(screen.getByRole("tab", { name: "guide.md" })).toBeTruthy();
    expect(document.querySelector("[data-unsaved-close]")).not.toBeNull();
    expect(
      tabWrapper(screen.getByRole("tab", { name: "guide.md" })).querySelector(
        "[data-dirty-dot]",
      ),
    ).not.toBeNull();
  });

  it("activates an inactive dirty file tab on close request so the conflict banner is visible", async () => {
    const backend = twoFileBackend(() => {
      throw fsRpcError({ code: "conflict", currentModifiedMs: 1500 }, "file changed");
    });
    renderPanel({ call: backend.call });

    // guide.md dirty（自动固定为常驻标签）后，目录树仍在分栏右侧：直接点 README.md
    // 开一个预览标签，把 guide.md 挤到非当前标签。
    await openGuideFile();
    await makeGuideDirty();
    const readmeRow = await waitFor(() => {
      const node = document.querySelector<HTMLElement>('[data-fs-path="README.md"]');
      if (node === null) throw new Error("README.md row not rendered");
      return node;
    });
    fireEvent.click(readmeRow);
    await waitFor(() =>
      expect(screen.getByRole("heading", { level: 1, name: "Readme" })).toBeTruthy(),
    );

    const guideTab = screen.getByRole("tab", { name: "guide.md" });
    expect(guideTab.getAttribute("aria-selected")).toBe("false");
    const pane = document.querySelector<HTMLElement>(
      `[data-file-pane="${tabId(guideTab)}"]`,
    )!;
    expect(pane.className).toContain("hidden");

    // 点非当前 dirty 标签的 ×：立即激活它并弹出确认条。
    fireEvent.click(closeButton(guideTab));
    expect(guideTab.getAttribute("aria-selected")).toBe("true");
    expect(pane.className).not.toContain("hidden");
    const alert = document.querySelector<HTMLElement>("[data-unsaved-close]")!;
    expect(alert).not.toBeNull();

    // 保存失败（冲突）：标签与确认条都留着，冲突横幅在可见面板里。
    fireEvent.click(within(alert).getByRole("button", { name: "保存并关闭" }));
    await waitFor(() =>
      expect(document.querySelector("[data-conflict-banner]")).not.toBeNull(),
    );
    expect(guideTab.getAttribute("aria-selected")).toBe("true");
    expect(pane.className).not.toContain("hidden");
    expect(pane.querySelector("[data-conflict-banner]")).not.toBeNull();
    expect(screen.getByRole("tab", { name: "guide.md" })).toBeTruthy();
    expect(document.querySelector("[data-unsaved-close]")).not.toBeNull();
  });

  it("Cancel keeps and Discard closes an inactive dirty tab after activation", async () => {
    const backend = twoFileBackend();
    renderPanel({ call: backend.call });

    await openGuideFile();
    await makeGuideDirty();
    await waitFor(() =>
      expect(document.querySelector('[data-fs-path="README.md"]')).not.toBeNull(),
    );
    fireEvent.click(document.querySelector('[data-fs-path="README.md"]')!);
    await waitFor(() =>
      expect(screen.getByRole("heading", { level: 1, name: "Readme" })).toBeTruthy(),
    );

    // Cancel：激活 dirty 标签后保留它，确认条收起。
    let guideTab = screen.getByRole("tab", { name: "guide.md" });
    expect(guideTab.getAttribute("aria-selected")).toBe("false");
    fireEvent.click(closeButton(guideTab));
    expect(guideTab.getAttribute("aria-selected")).toBe("true");
    fireEvent.click(
      within(document.querySelector<HTMLElement>("[data-unsaved-close]")!).getByRole(
        "button",
        { name: "取消" },
      ),
    );
    expect(document.querySelector("[data-unsaved-close]")).toBeNull();
    expect(screen.getByRole("tab", { name: "guide.md" })).toBeTruthy();
    expect(guideTab.getAttribute("aria-selected")).toBe("true");

    // 先切回 README.md 再点 dirty 标签的 × → Discard：不写盘直接关掉。
    fireEvent.click(screen.getByRole("tab", { name: "README.md" }));
    guideTab = screen.getByRole("tab", { name: "guide.md" });
    expect(guideTab.getAttribute("aria-selected")).toBe("false");
    fireEvent.click(closeButton(guideTab));
    expect(guideTab.getAttribute("aria-selected")).toBe("true");
    fireEvent.click(
      within(document.querySelector<HTMLElement>("[data-unsaved-close]")!).getByRole(
        "button",
        { name: "放弃修改" },
      ),
    );
    expect(screen.queryByRole("tab", { name: "guide.md" })).toBeNull();
    expect(document.querySelector("[data-unsaved-close]")).toBeNull();
    expect(callsOf(backend.calls, "thread/fs/writeText")).toHaveLength(0);
  });

  // ---- 5. 文件标签草稿保活 -------------------------------------------------

  it("keeps file-tab drafts alive while hidden on another tab", async () => {
    const backend = guideBackend();
    renderPanel({ call: backend.call });
    await openGuideFile();
    await makeGuideDirty("# Draft kept");

    const guideTab = screen.getByRole("tab", { name: "guide.md" });
    const pane = document.querySelector<HTMLElement>(
      `[data-file-pane="${tabId(guideTab)}"]`,
    )!;
    expect(pane.className).toContain("flex");
    expect(pane.className).not.toContain("hidden");

    // 切到新启动器标签：文件标签仍在 DOM，但整块 hidden。
    fireEvent.click(screen.getByRole("button", { name: "新建标签页" }));
    expect(screen.getByRole("heading", { name: "工作区" })).toBeTruthy();
    expect(pane.className).toContain("hidden");
    expect((document.querySelector("textarea") as HTMLTextAreaElement).value).toBe(
      "# Draft kept",
    );

    // 切回文件标签：草稿原样在。
    fireEvent.click(screen.getByRole("tab", { name: "guide.md" }));
    expect(pane.className).not.toContain("hidden");
    expect((document.querySelector("textarea") as HTMLTextAreaElement).value).toBe(
      "# Draft kept",
    );
    expect(
      tabWrapper(screen.getByRole("tab", { name: "guide.md" })).querySelector(
        "[data-dirty-dot]",
      ),
    ).not.toBeNull();
  });

  // ---- 6. Live Preview 保活 ------------------------------------------------

  describe("Live Preview keep-alive", () => {
    it("mounts the frame when the preview tab is open, hides it on other tabs, and unmounts on close", () => {
      renderPanel({ livePreviewEnabled: true, previewProps });
      // 未打开预览标签时即使开关开着也不挂载。
      expect(screen.queryByTestId("preview-frame")).toBeNull();

      fireEvent.click(card("preview"));
      expect(screen.getByRole("tab", { name: "实时演播台" })).toBeTruthy();
      expect(screen.getByTestId("preview-frame")).toBeTruthy();

      // 切到另一个标签：frame 仍挂载、整块 hidden。
      fireEvent.click(screen.getByRole("button", { name: "新建标签页" }));
      expect(screen.getByRole("heading", { name: "工作区" })).toBeTruthy();
      const frame = screen.getByTestId("preview-frame");
      expect(frame.closest(".hidden")).not.toBeNull();

      // 关闭预览标签：整块卸载。
      fireEvent.click(closeButton(screen.getByRole("tab", { name: "实时演播台" })));
      expect(screen.queryByRole("tab", { name: "实时演播台" })).toBeNull();
      expect(screen.queryByTestId("preview-frame")).toBeNull();
    });

    it("remounts the iframe when the preview threadId changes", () => {
      const { rerender } = renderPanel({
        livePreviewEnabled: true,
        previewProps,
      });
      fireEvent.click(card("preview"));
      const first = screen.getByTestId("preview-frame");

      rerender(
        <PanelHarness
          livePreviewEnabled
          previewProps={{ ...previewProps, threadId: "t2" }}
        />,
      );
      const second = screen.getByTestId("preview-frame");
      expect(second).toBeTruthy();
      expect(second).not.toBe(first);
    });
  });

  // ---- 7. 既有行为适配 -----------------------------------------------------

  describe("subagents tab", () => {
    it("shows the child list on the subagents tab and opens a card", () => {
      const onOpenTask = vi.fn();
      renderPanel({
        railRows: [
          {
            taskId: "task-7",
            objective: "整理日志",
            state: "running",
            lastStep: "读文件",
            finished: false,
            parentTaskId: null,
            usage: { inputTokens: 0, outputTokens: 0, cacheReadTokens: 0 },
            subagentRole: null,
            model: null,
          },
        ],
        onOpenTask,
      });
      fireEvent.click(card("subagents"));
      fireEvent.click(screen.getByRole("button", { name: /查看子 agent task-7/ }));
      expect(onOpenTask).toHaveBeenCalledWith("task-7");
    });

    it("shows the trace without a second back button of its own", () => {
      const onBack = vi.fn();
      renderPanel({
        selectedTaskId: "t1",
        traceProps: { ...traceProps, onBack },
      });
      fireEvent.click(card("subagents"));
      expect(screen.getByText("first line")).toBeTruthy();
      expect(screen.queryByText("暂无子 agent")).toBeNull();
      expect(screen.queryByRole("button", { name: /返回子 agent 列表/ })).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: /全部/ }));
      expect(onBack).toHaveBeenCalled();
    });

    it("names the tab plainly when there are no children", () => {
      renderPanel({ railRows: [] });
      fireEvent.click(card("subagents"));
      const tab = screen.getByRole("tab", { name: "子 agent" });
      expect(tab.textContent).toBe("子 agent");
    });

    it("shows active over total with a spinning ring while any child is running", () => {
      renderPanel({
        railRows: [
          railRow("a", "running"),
          railRow("b", "waiting_for_permission"),
          railRow("c", "completed"),
        ],
        activeCount: 2,
      });
      fireEvent.click(card("subagents"));
      const tab = screen.getByRole("tab", { name: /子 agent/ });
      expect(tab.textContent).toContain("2/3");
      const icon = tab.querySelector("[data-subagent-status-icon]");
      expect(icon).not.toBeNull();
      expect(icon!.getAttribute("data-variant")).toBe("ring");
    });

    it("shows just the total once every child has settled", () => {
      renderPanel({
        railRows: [railRow("a", "completed"), railRow("b", "failed")],
        activeCount: 0,
      });
      fireEvent.click(card("subagents"));
      const tab = screen.getByRole("tab", { name: /子 agent/ });
      expect(tab.textContent).toContain("子 agent 2");
      expect(tab.querySelector("[data-subagent-status-icon]")).toBeNull();
    });
  });

  describe("processes tab", () => {
    it("lists processes on the processes tab and opens one", () => {
      const onOpenProcess = vi.fn();
      renderPanel({
        processProps: { ...processProps, onOpenProcess },
      });
      fireEvent.click(card("processes"));
      expect(screen.getByText("dev")).toBeTruthy();
      fireEvent.click(screen.getByRole("button", { name: /查看进程 dev/ }));
      expect(onOpenProcess).toHaveBeenCalledWith("proc_1");
    });

    it("shows process detail with output when one is selected", () => {
      renderPanel({
        processProps: {
          ...processProps,
          selectedProcessId: "proc_1",
          output: { stdout: "ready on 3000\n", stderr: "", truncated: false },
        },
      });
      fireEvent.click(card("processes"));
      expect(screen.getByText(/ready on 3000/)).toBeTruthy();
      expect(screen.getByRole("button", { name: /返回进程列表/ })).toBeTruthy();
    });

    const tabWith = (processes: ProcessInfo[]) => {
      renderPanel({ processProps: { ...processProps, processes } });
      fireEvent.click(card("processes"));
      return screen.getByRole("tab", { name: /后台进程/ });
    };

    it("names the tab plainly when there are no processes", () => {
      expect(tabWith([]).textContent).toBe("后台进程");
    });

    it("shows a spinning ring and active over total while a process is starting or running", () => {
      const tab = tabWith([proc("a", "starting"), proc("b", "running"), proc("c", "exited")]);
      expect(tab.textContent).toContain("2/3");
      const icon = tab.querySelector("[data-process-status-icon]");
      expect(icon).not.toBeNull();
      expect(icon!.getAttribute("data-variant")).toBe("ring");
    });

    it("shows the ready dot when every active process is merely ready", () => {
      const tab = tabWith([proc("a", "ready"), proc("b", "killed")]);
      expect(tab.textContent).toContain("1/2");
      const icon = tab.querySelector("[data-process-status-icon]");
      expect(icon).not.toBeNull();
      expect(icon!.getAttribute("data-variant")).toBe("ready");
    });

    it("shows just the total once every process has settled", () => {
      const tab = tabWith([proc("a", "exited"), proc("b", "killed")]);
      expect(tab.textContent).toContain("后台进程 2");
      expect(tab.querySelector("[data-process-status-icon]")).toBeNull();
    });
  });

  describe("inference tab", () => {
    it("renders the inference tab and its panel when the flag is on", () => {
      renderPanel({
        inferenceTelemetryEnabled: true,
        inferenceProps: { snapshot },
      });
      fireEvent.click(card("inference"));
      expect(screen.getByRole("tab", { name: "推理速度" })).toBeTruthy();
      expect(screen.getByTestId("inference-panel")).toBeTruthy();
    });

    it("does not render an inference card when the flag is off", () => {
      renderPanel({ inferenceTelemetryEnabled: false, inferenceProps: { snapshot } });
      expect(queryCard("inference")).toBeNull();
    });
  });

  it("highlights the active tab with accent text and bottom indicator border", () => {
    renderPanel({ livePreviewEnabled: true, previewProps });
    fireEvent.click(card("files"));
    fireEvent.click(screen.getByRole("button", { name: "新建标签页" }));
    fireEvent.click(card("preview"));
    const previewTab = screen.getByRole("tab", { name: "实时演播台" });
    const filesTab = screen.getByRole("tab", { name: "文件" });
    expect(previewTab.className).toContain("text-accent-fg");
    expect(previewTab.className).toContain("border-accent-solid");
    expect(filesTab.className).toContain("border-transparent");
  });

  // ---- 宽度 / 拖拽 / 预览演示加宽 ------------------------------------------

  describe("panel width and resize", () => {
    it("widens to 640px only in preview demo mode and never persists it", () => {
      const { rerender } = renderPanel({
        livePreviewEnabled: true,
        previewProps,
      });
      fireEvent.click(card("preview"));
      expect(sectionWidth()).toBe(`${DEFAULT_PANEL_WIDTH}px`);

      rerender(
        <PanelHarness
          livePreviewEnabled
          previewProps={{ ...previewProps, state: { ...previewState, demoWide: true } }}
        />,
      );
      // 640px 仍受视口安全上限约束（jsdom 视口 1024 → 60% = 614）。
      const capped = Math.min(
        640,
        Math.max(320, Math.floor(window.innerWidth * 0.6)),
        window.innerWidth,
      );
      expect(sectionWidth()).toBe(`${capped}px`);
      expect(capped).toBeGreaterThan(DEFAULT_PANEL_WIDTH);
      expect(localStorage.getItem(PANEL_WIDTH_STORAGE_KEY)).toBeNull();

      // 切走预览标签：临时宽度只属于预览，立刻还原。
      fireEvent.click(screen.getByRole("button", { name: "新建标签页" }));
      expect(sectionWidth()).toBe(`${DEFAULT_PANEL_WIDTH}px`);
      expect(localStorage.getItem(PANEL_WIDTH_STORAGE_KEY)).toBeNull();
    });

    it("never widens preview on mobile", () => {
      renderPanel({
        isMobile: true,
        livePreviewEnabled: true,
        previewProps: { ...previewProps, state: { ...previewState, demoWide: true } },
      });
      fireEvent.click(card("preview"));
      expect(sectionWidth()).toBe("");
    });

    it("renders an explicit effectiveWidth and switches drawer mode by its 480px threshold", async () => {
      const backend = guideBackend();
      // 311 既 < 480 也小于本地 360（预算确实在钳制），按抽屉阈值判定。
      renderPanel({ call: backend.call, effectiveWidth: 311 });
      expect(sectionWidth()).toBe("311px");

      await openGuideFile();
      // 311 < 480 → 抽屉模式：目录树不挤成左右分栏，没有分隔条。
      expect(screen.queryByRole("separator", { name: "调整文件目录宽度" })).toBeNull();

      // 手动展开目录树 → 以抽屉覆盖，而不是硬挤左右双栏。
      fireEvent.click(document.querySelector<HTMLButtonElement>("[data-toggle-file-tree]")!);
      expect(document.querySelector("[data-file-tree-drawer]")).not.toBeNull();
      expect(document.querySelector("[data-file-tree-backdrop]")).not.toBeNull();
      expect(screen.queryByRole("separator", { name: "调整文件目录宽度" })).toBeNull();
    });

    it("keeps the tree open and splits when the desktop budget passes the default files-tab width", async () => {
      const origWidth = window.innerWidth;
      Object.defineProperty(window, "innerWidth", { value: 1440, configurable: true });
      try {
        const backend = guideBackend();
        // MainLayout 在宽屏 files 标签下下发的预算宽度就是默认 360（未钳制）。
        const { rerender } = renderPanel({
          call: backend.call,
          effectiveWidth: DEFAULT_PANEL_WIDTH,
        });
        fireEvent.click(card("files"));
        await waitFor(() =>
          expect(document.querySelector('[data-fs-path="docs/guide.md"]')).not.toBeNull(),
        );
        fireEvent.click(document.querySelector('[data-fs-path="docs/guide.md"]')!);
        await waitFor(() =>
          expect(screen.getByRole("heading", { level: 1, name: "Hello" })).toBeTruthy(),
        );

        // 宽屏默认 360px 下点文件不应把目录树当抽屉收起（否则永远不会自动加宽）。
        const host = document.querySelector<HTMLElement>("[data-files-pane-host]");
        expect(host).not.toBeNull();
        expect(host!.className).not.toContain("hidden");

        // 分栏自动加宽广播 640 后，预算随之更新：进入左右分栏而非抽屉。
        rerender(<PanelHarness call={backend.call} effectiveWidth={640} />);
        expect(host!.className).toContain("border-l");
        expect(document.querySelector("[data-file-tree-drawer]")).toBeNull();
        expect(document.querySelector("[data-file-tree-backdrop]")).toBeNull();
        expect(screen.queryByRole("separator", { name: "调整文件目录宽度" })).not.toBeNull();
      } finally {
        Object.defineProperty(window, "innerWidth", { value: origWidth, configurable: true });
      }
    });

    it("caps a persisted normal width at 60% of the viewport", () => {
      localStorage.setItem(PANEL_WIDTH_STORAGE_KEY, "900");
      const origWidth = window.innerWidth;
      Object.defineProperty(window, "innerWidth", { value: 1024, configurable: true });
      try {
        renderPanel();
        // min(900, max(320, floor(1024 * 0.6)) = 614, 1024) = 614
        expect(sectionWidth()).toBe("614px");
      } finally {
        Object.defineProperty(window, "innerWidth", { value: origWidth, configurable: true });
      }
    });

    it("mounts a drag shield over the panel body while resizing and removes it on mouseup", () => {
      renderPanel();
      expect(screen.queryByTestId("detail-panel-drag-shield")).toBeNull();

      const handle = screen.getByRole("separator", { name: "调整会话详情栏宽度" });
      fireEvent.mouseDown(handle, { clientX: 600 });
      expect(screen.getByTestId("detail-panel-drag-shield")).toBeTruthy();

      fireEvent.mouseMove(document, { clientX: 540 });
      fireEvent.mouseUp(document);
      expect(screen.queryByTestId("detail-panel-drag-shield")).toBeNull();
    });

    it("starts dragging from the effective width in demoWide mode and exits demoWide on move", () => {
      const toggleDemoWide = vi.fn();
      const { rerender } = renderPanel({
        livePreviewEnabled: true,
        previewProps: {
          ...previewProps,
          state: { ...previewState, demoWide: true, toggleDemoWide },
        },
      });
      fireEvent.click(card("preview"));
      const initialEffective = Math.min(
        640,
        Math.max(320, Math.floor(window.innerWidth * 0.6)),
        window.innerWidth,
      );
      expect(sectionWidth()).toBe(`${initialEffective}px`);

      const handle = screen.getByRole("separator", { name: "调整会话详情栏宽度" });
      fireEvent.mouseDown(handle, { clientX: 500 });
      // 向右拖 100px（缩窄）：从 effectiveWidth 起算，立即退出 demoWide。
      fireEvent.mouseMove(document, { clientX: 600 });
      expect(toggleDemoWide).toHaveBeenCalledTimes(1);

      // 模拟父状态因 toggleDemoWide 变为 false。
      rerender(
        <PanelHarness
          livePreviewEnabled
          previewProps={{
            ...previewProps,
            state: { ...previewState, demoWide: false, toggleDemoWide },
          }}
        />,
      );
      fireEvent.mouseUp(document);
      expect(sectionWidth()).toBe(`${initialEffective - 100}px`);
    });

    it("recomputes the demoWide viewport safety cap on window resize", () => {
      const origWidth = window.innerWidth;
      Object.defineProperty(window, "innerWidth", { value: 1200, configurable: true });
      try {
        renderPanel({
          livePreviewEnabled: true,
          previewProps: {
            ...previewProps,
            state: { ...previewState, demoWide: true },
          },
        });
        fireEvent.click(card("preview"));
        expect(sectionWidth()).toBe("640px");

        act(() => {
          Object.defineProperty(window, "innerWidth", { value: 800, configurable: true });
          window.dispatchEvent(new Event("resize"));
        });
        // 800 * 0.6 = 480 < 640
        expect(sectionWidth()).toBe("480px");
      } finally {
        Object.defineProperty(window, "innerWidth", { value: origWidth, configurable: true });
      }
    });

    it("closes through the panel header", () => {
      const { onClose } = renderPanel();
      fireEvent.click(screen.getByRole("button", { name: "关闭详情" }));
      expect(onClose).toHaveBeenCalled();
    });

    // 右栏宽度可拖拽：手柄在左缘，往左拖变宽。桌面端才有手柄。
    it("resizes by dragging the left-edge handle and persists the width", () => {
      renderPanel();
      expect(sectionWidth()).toBe(`${DEFAULT_PANEL_WIDTH}px`);

      const handle = screen.getByRole("separator", { name: "调整会话详情栏宽度" });
      fireEvent.mouseDown(handle, { clientX: 500 });
      fireEvent.mouseMove(document, { clientX: 440 }); // 往左 60px → 变宽 60px
      fireEvent.mouseUp(document);

      expect(sectionWidth()).toBe(`${DEFAULT_PANEL_WIDTH + 60}px`);
      expect(localStorage.getItem(PANEL_WIDTH_STORAGE_KEY)).toBe(
        String(DEFAULT_PANEL_WIDTH + 60),
      );
    });

    it("omits the resize handle on mobile", () => {
      renderPanel({ isMobile: true });
      expect(screen.queryByRole("separator", { name: "调整会话详情栏宽度" })).toBeNull();
    });
  });

  // ---- 5. 文件树搬动后重映射已打开的文件标签 -------------------------------

  it("remaps an open file tab's path when the explorer moves that file into a folder", async () => {
    const docsEntry: ThreadFsEntry = {
      name: "docs",
      path: "docs",
      isDir: true,
      size: null,
      modifiedMs: null,
    };
    const dirs: Record<string, ThreadFsEntry[]> = {
      "": [readmeEntry(), docsEntry],
      docs: [],
    };
    const handlers = {
      dirs,
      readText: (params: Record<string, unknown>) => ({
        path: String(params.path),
        content: README_CONTENT,
        size: new TextEncoder().encode(README_CONTENT).length,
        modifiedMs: 1000,
      }),
    };
    const backend = makeBackend(handlers);
    // 包一层接管 `thread/fs/move`：把移动落进内存目录表，后续 list 才看得到结果。
    const call: RpcCall = async <T,>(method: string, params: unknown): Promise<T> => {
      if (method === "thread/fs/move") {
        const record = (params ?? {}) as Record<string, unknown>;
        backend.calls.push({ method, params: record });
        const sourcePath = String(record.sourcePath);
        const targetDir = String(record.targetDir ?? "");
        const toPath = targetDir === "" ? sourcePath : `${targetDir}/${sourcePath}`;
        const fromDir = sourcePath.includes("/") ? sourcePath.slice(0, sourcePath.lastIndexOf("/")) : "";
        dirs[fromDir] = (dirs[fromDir] ?? []).filter((e) => e.path !== sourcePath);
        dirs[targetDir] = [
          ...(dirs[targetDir] ?? []),
          { ...readmeEntry(), name: "README.md", path: toPath },
        ];
        return { fromPath: sourcePath, toPath, moved: true } as unknown as T;
      }
      return backend.call<T>(method, params);
    };

    renderPanel({ call });

    // 从文件树打开根目录的 README.md 文件标签。
    fireEvent.click(card("files"));
    const readmeRow = await waitFor(() => {
      const node = document.querySelector<HTMLElement>('[data-fs-path="README.md"]');
      if (node === null) throw new Error("README.md row not rendered");
      return node;
    });
    fireEvent.click(readmeRow);
    await waitFor(() =>
      expect(screen.getByRole("tab", { name: "README.md" }).getAttribute("title")).toBe(
        "README.md",
      ),
    );

    // 铺合成矩形后把 README.md 拖到 docs 行上。
    // 打开文件后活动标签变成文件标签，目录树仍在分栏右侧可见，直接拖拽。
    const readmeRowAgain = await waitFor(() => {
      const node = document.querySelector<HTMLElement>('[data-fs-path="README.md"]');
      if (node === null) throw new Error("README.md row not re-rendered");
      return node;
    });
    const surface = document.querySelector<HTMLElement>("[data-fs-tree-surface]")!;
    const docsRow = document.querySelector<HTMLElement>('[data-fs-path="docs"]')!;
    const rectOf = (top: number, height = 24): DOMRect =>
      ({
        left: 0,
        top,
        right: 200,
        bottom: top + height,
        width: 200,
        height,
        x: 0,
        y: top,
        toJSON: () => ({}),
      }) as DOMRect;
    surface.getBoundingClientRect = () => rectOf(0, 200);
    readmeRowAgain.getBoundingClientRect = () => rectOf(0);
    docsRow.getBoundingClientRect = () => rectOf(24);

    fireEvent.pointerDown(readmeRowAgain, { clientX: 100, clientY: 12, button: 0, pointerId: 1 });
    fireEvent.pointerMove(window, { clientX: 100, clientY: 36, pointerId: 1 });
    fireEvent.pointerUp(window, { pointerId: 1 });

    await waitFor(() =>
      expect(callsOf(backend.calls, "thread/fs/move")).toHaveLength(1),
    );
    expect(callsOf(backend.calls, "thread/fs/move")[0].params).toMatchObject({
      threadId: "t1",
      sourcePath: "README.md",
      targetDir: "docs",
      overwrite: false,
    });

    // 已打开的 README.md 标签跟着搬走：标签 title（路径）更新为 docs/README.md。
    await waitFor(() =>
      expect(screen.getByRole("tab", { name: "README.md" }).getAttribute("title")).toBe(
        "docs/README.md",
      ),
    );
  });

  // ---- 6b. 删除同步关闭已打开的文件标签 ----------------------------------------

  describe("file tree delete tab cleanup", () => {
    it("closes the open file tab when its file is deleted from the tree", async () => {
      const backend = guideBackend();
      const { container } = renderPanel({ call: backend.call });
      await openGuideFile();
      // 打开后文件标签存在，且目录树仍可见（预览文件标签旁的分栏树）。
      expect(screen.getByRole("tab", { name: "guide.md" })).toBeTruthy();

      const row = container.querySelector<HTMLElement>('[data-fs-path="docs/guide.md"]');
      if (row === null) throw new Error("guide row not rendered");
      fireEvent.contextMenu(row, { clientX: 40, clientY: 100 });
      const menu = await screen.findByRole("menu");
      fireEvent.click(within(menu).getByRole("menuitem", { name: "删除" }));
      const dialog = await screen.findByRole("dialog");
      fireEvent.click(within(dialog).getByRole("button", { name: "永久删除" }));

      await waitFor(() =>
        expect(screen.queryByRole("tab", { name: "guide.md" })).toBeNull(),
      );
      expect(callsOf(backend.calls, "thread/fs/delete")).toHaveLength(1);
      expect(callsOf(backend.calls, "thread/fs/delete")[0].params).toMatchObject({
        threadId: "t1",
        path: "docs/guide.md",
      });
    });
  });

  // ---- 6c. 文件树拖拽到主会话投放区 ------------------------------------------

  describe("file tree drag to main session wiring", () => {
    it("forwards drag-over state and the dropped entry with the workspace root", async () => {
      const backend = guideBackend();
      const mainRef = createRef<HTMLDivElement>();
      const onMainSessionDragOverChange = vi.fn();
      const onDropToMainSession = vi.fn();
      renderPanel({
        call: backend.call,
        mainDropTargetRef: mainRef,
        onMainSessionDragOverChange,
        onDropToMainSession,
      });
      // 挂一个真实的「主会话投放区」元素并铺合成矩形（jsdom 的矩形恒为 0）。
      render(<div ref={mainRef} data-test-main-drop="true" />);
      const mainEl = document.querySelector<HTMLElement>('[data-test-main-drop="true"]');
      if (mainEl === null) throw new Error("main drop target not rendered");
      mainEl.getBoundingClientRect = () =>
        ({ left: 800, top: 80, right: 1200, bottom: 380, width: 400, height: 300, x: 800, y: 80, toJSON: () => ({}) }) as DOMRect;

      fireEvent.click(card("files"));
      const row = await waitFor(() => {
        const node = document.querySelector<HTMLElement>('[data-fs-path="docs/guide.md"]');
        if (node === null) throw new Error("guide row not rendered");
        return node;
      });
      const surface = document.querySelector<HTMLElement>("[data-fs-tree-surface]");
      if (surface === null) throw new Error("file tree surface not rendered");
      const rectOf = (top: number, height = 24): DOMRect =>
        ({ left: 0, top, right: 200, bottom: top + height, width: 200, height, x: 0, y: top, toJSON: () => ({}) }) as DOMRect;
      surface.getBoundingClientRect = () => rectOf(0, 200);
      row.getBoundingClientRect = () => rectOf(0);

      // 树内按下 → 指针移出树外、落在主会话投放区矩形内。
      fireEvent.pointerDown(row, { clientX: 100, clientY: 12, button: 0, pointerId: 1 });
      fireEvent.pointerMove(window, { clientX: 900, clientY: 120, pointerId: 1 });
      expect(onMainSessionDragOverChange).toHaveBeenLastCalledWith(true);

      fireEvent.pointerUp(window, { pointerId: 1 });
      await waitFor(() =>
        expect(onDropToMainSession).toHaveBeenCalledWith(
          expect.objectContaining({ path: "docs/guide.md", isDir: false }),
          "/Users/me/project",
        ),
      );
      expect(onMainSessionDragOverChange).toHaveBeenLastCalledWith(false);
      expect(callsOf(backend.calls, "thread/fs/move")).toHaveLength(0);
    });
  });

  // ---- 7. 左右分栏文件工作区 ------------------------------------------------

  describe("split-pane file workspace", () => {
    /** 保活的 FileExplorerPane 宿主（单实例，`files` 与所有 `file` 标签共用）。 */
    function fileTreeHost(): HTMLElement | null {
      return document.querySelector<HTMLElement>("[data-files-pane-host]");
    }

    /** 文件标签里的 `FileTabPane` 容器。 */
    function filePaneOf(tab: HTMLElement): HTMLElement {
      const pane = document.querySelector<HTMLElement>(
        `[data-file-pane="${tabId(tab)}"]`,
      );
      if (!pane) throw new Error("file pane not rendered");
      return pane;
    }

    it("turns the files tab into a preview file tab and shows content + compact tree side by side", async () => {
      const backend = guideBackend();
      renderPanel({ call: backend.call });
      await openGuideFile();

      // 「文件」标签原地转成预览文件标签：不留冗余的「文件」标签，标题斜体。
      expect(screen.queryByRole("tab", { name: "文件" })).toBeNull();
      const guideTab = screen.getByRole("tab", { name: "guide.md" });
      expect(guideTab.getAttribute("aria-selected")).toBe("true");
      expect(guideTab.getAttribute("data-tab-preview")).toBe("true");
      expect(guideTab.querySelector("span")!.className).toContain("italic");

      // 左侧内容区与右侧目录树同时可见。
      expect(filePaneOf(guideTab).className).not.toContain("hidden");
      const host = fileTreeHost();
      expect(host).not.toBeNull();
      expect(host!.className).not.toContain("hidden");
      expect(host!.className).toContain("border-l");

      // 目录树里被点击的文件高亮，且切到 compact 模式（隐藏根目录名）。
      const activeRow = document.querySelector<HTMLElement>('[data-fs-path="docs/guide.md"]');
      expect(activeRow).not.toBeNull();
      expect(activeRow!.getAttribute("data-fs-active")).toBe("true");
      expect(activeRow!.getAttribute("aria-current")).toBe("true");
      expect(document.querySelector('[title="/Users/me/project"]')).toBeNull();
    });

    it("replaces the preview tab in place while keeping the same FileExplorerPane mounted (no root reload)", async () => {
      const backend = twoFileBackend();
      renderPanel({ call: backend.call });
      await openGuideFile();

      const hostBefore = fileTreeHost();
      expect(hostBefore).not.toBeNull();
      const listCountBefore = callsOf(backend.calls, "thread/fs/list").length;

      fireEvent.click(document.querySelector('[data-fs-path="README.md"]')!);
      await waitFor(() =>
        expect(screen.getByRole("heading", { level: 1, name: "Readme" })).toBeTruthy(),
      );

      const readmeTab = screen.getByRole("tab", { name: "README.md" });
      expect(readmeTab.getAttribute("data-tab-preview")).toBe("true");
      expect(screen.queryByRole("tab", { name: "guide.md" })).toBeNull();
      // 目录树仍是同一个 DOM 节点，且没有多出一次根目录列举。
      expect(fileTreeHost()).toBe(hostBefore);
      expect(callsOf(backend.calls, "thread/fs/list")).toHaveLength(listCountBefore);
      const activeRow = document.querySelector<HTMLElement>('[data-fs-path="README.md"]');
      expect(activeRow!.getAttribute("data-fs-active")).toBe("true");
    });

    it("pins a preview when double-clicking the tree row, and when double-clicking the preview tab", async () => {
      const backend = twoFileBackend();
      renderPanel({ call: backend.call });
      await openGuideFile();

      const guideTab = screen.getByRole("tab", { name: "guide.md" });
      expect(guideTab.getAttribute("data-tab-preview")).toBe("true");

      // 标签条双击预览标签 → 固定（不再带 data-tab-preview / italic）。
      fireEvent.doubleClick(guideTab);
      await waitFor(() =>
        expect(
          screen.getByRole("tab", { name: "guide.md" }).getAttribute("data-tab-preview"),
        ).toBeNull(),
      );
      expect(
        screen.getByRole("tab", { name: "guide.md" }).querySelector("span")!.className,
      ).not.toContain("italic");

      // 预览 README.md，再双击目录树里的行 → 固定。
      fireEvent.click(document.querySelector('[data-fs-path="README.md"]')!);
      await waitFor(() =>
        expect(screen.getByRole("heading", { level: 1, name: "Readme" })).toBeTruthy(),
      );
      const readmeTab = screen.getByRole("tab", { name: "README.md" });
      expect(readmeTab.getAttribute("data-tab-preview")).toBe("true");
      fireEvent.doubleClick(document.querySelector('[data-fs-path="README.md"]')!);
      await waitFor(() =>
        expect(
          screen.getByRole("tab", { name: "README.md" }).getAttribute("data-tab-preview"),
        ).toBeNull(),
      );
      expect(
        screen.getByRole("tab", { name: "README.md" }).querySelector("span")!.className,
      ).not.toContain("italic");
    });

    it("toggles the right file tree from the toolbar and keeps it mounted while hidden", async () => {
      const backend = guideBackend();
      renderPanel({ call: backend.call });
      await openGuideFile();

      const hostBefore = fileTreeHost();
      const toggle = document.querySelector<HTMLButtonElement>("[data-toggle-file-tree]")!;
      expect(toggle).not.toBeNull();
      expect(toggle.getAttribute("aria-pressed")).toBe("true");
      expect(toggle.getAttribute("aria-label")).toBe("隐藏文件目录");

      fireEvent.click(toggle);
      expect(fileTreeHost()!.className).toContain("hidden");
      expect(fileTreeHost()).toBe(hostBefore);
      const toggleClosed = document.querySelector<HTMLButtonElement>("[data-toggle-file-tree]")!;
      expect(toggleClosed.getAttribute("aria-pressed")).toBe("false");
      expect(toggleClosed.getAttribute("aria-label")).toBe("显示文件目录");
      // 收起目录树时分隔条消失，内容区占满全宽（不再有分栏右列）。
      expect(screen.queryByRole("separator", { name: "调整文件目录宽度" })).toBeNull();

      fireEvent.click(toggleClosed);
      expect(fileTreeHost()!.className).not.toContain("hidden");
      expect(fileTreeHost()).toBe(hostBefore);
      expect(screen.getByRole("separator", { name: "调整文件目录宽度" })).toBeTruthy();
    });

    it("focuses the open file tab and re-opens the tree when choosing 文件 from the launcher", async () => {
      const backend = guideBackend();
      renderPanel({ call: backend.call });
      await openGuideFile();

      // 收起重开目录树，切到新启动器标签。
      fireEvent.click(document.querySelector<HTMLButtonElement>("[data-toggle-file-tree]")!);
      expect(fileTreeHost()!.className).toContain("hidden");
      fireEvent.click(screen.getByRole("button", { name: "新建标签页" }));
      expect(screen.getByRole("heading", { name: "工作区" })).toBeTruthy();

      fireEvent.click(card("files"));
      await waitFor(() =>
        expect(screen.getByRole("tab", { name: "guide.md" }).getAttribute("aria-selected")).toBe(
          "true",
        ),
      );
      // 聚焦已有文件标签，不新开「文件」标签，冗余的 new_tab 启动器被移除。
      expect(screen.queryByRole("tab", { name: "文件" })).toBeNull();
      expect(screen.queryByRole("tab", { name: "新标签页" })).toBeNull();
      expect(fileTreeHost()!.className).not.toContain("hidden");
    });

    it("auto-widens to 640px at a 1280px viewport without persisting, and restores when leaving split state", async () => {
      const origWidth = window.innerWidth;
      Object.defineProperty(window, "innerWidth", { value: 1280, configurable: true });
      try {
        const backend = twoFileBackend();
        renderPanel({ call: backend.call });
        await openGuideFile();

        expect(sectionWidth()).toBe("640px");
        expect(localStorage.getItem(PANEL_WIDTH_STORAGE_KEY)).toBeNull();

        // 收起目录树 → 回到用户自己的 360px。
        fireEvent.click(document.querySelector<HTMLButtonElement>("[data-toggle-file-tree]")!);
        expect(sectionWidth()).toBe(`${DEFAULT_PANEL_WIDTH}px`);
        expect(localStorage.getItem(PANEL_WIDTH_STORAGE_KEY)).toBeNull();

        // 再展开 → 重新自动加宽。
        fireEvent.click(document.querySelector<HTMLButtonElement>("[data-toggle-file-tree]")!);
        expect(sectionWidth()).toBe("640px");

        // 切到其他标签 → 还原。
        fireEvent.click(screen.getByRole("button", { name: "新建标签页" }));
        fireEvent.click(card("subagents"));
        expect(sectionWidth()).toBe(`${DEFAULT_PANEL_WIDTH}px`);
        expect(localStorage.getItem(PANEL_WIDTH_STORAGE_KEY)).toBeNull();

        // 切回文件标签 → 又自动加宽。
        fireEvent.click(screen.getByRole("tab", { name: "guide.md" }));
        expect(sectionWidth()).toBe("640px");
      } finally {
        Object.defineProperty(window, "innerWidth", { value: origWidth, configurable: true });
      }
    });

    it("lets a manual panel drag override auto-widening and resets that override after leaving split state", async () => {
      const origWidth = window.innerWidth;
      Object.defineProperty(window, "innerWidth", { value: 1280, configurable: true });
      try {
        const backend = guideBackend();
        renderPanel({ call: backend.call });
        await openGuideFile();
        expect(sectionWidth()).toBe("640px");

        // 右拖 300px：640 - 300 = 340，用户自己定的宽度即时生效并持久化。
        const handle = screen.getByRole("separator", { name: "调整会话详情栏宽度" });
        fireEvent.mouseDown(handle, { clientX: 500 });
        fireEvent.mouseMove(document, { clientX: 800 });
        fireEvent.mouseUp(document);
        expect(sectionWidth()).toBe("340px");
        expect(localStorage.getItem(PANEL_WIDTH_STORAGE_KEY)).toBe("340");

        // 离开分栏态（收起目录树）再进入：手动覆盖已重置，恢复自动加宽。
        fireEvent.click(document.querySelector<HTMLButtonElement>("[data-toggle-file-tree]")!);
        expect(sectionWidth()).toBe("340px");
        fireEvent.click(document.querySelector<HTMLButtonElement>("[data-toggle-file-tree]")!);
        expect(sectionWidth()).toBe("640px");
      } finally {
        Object.defineProperty(window, "innerWidth", { value: origWidth, configurable: true });
      }
    });

    it("resizes the right file tree by dragging its vertical divider and persists the width", async () => {
      const backend = guideBackend();
      renderPanel({ call: backend.call });
      await openGuideFile();

      expect(fileTreeHost()!.style.width).toBe("220px");
      const handle = screen.getByRole("separator", { name: "调整文件目录宽度" });
      fireEvent.mouseDown(handle, { clientX: 500 });
      expect(screen.getByTestId("detail-panel-drag-shield")).toBeTruthy();
      fireEvent.mouseMove(document, { clientX: 460 }); // 往左 40px → 目录树变宽 40px
      fireEvent.mouseUp(document);

      expect(screen.queryByTestId("detail-panel-drag-shield")).toBeNull();
      expect(fileTreeHost()!.style.width).toBe("260px");
      expect(localStorage.getItem(FILE_TREE_WIDTH_STORAGE_KEY)).toBe("260");
    });

    it("clamps the rendered tree width so the file content keeps at least 240px", async () => {
      const origWidth = window.innerWidth;
      Object.defineProperty(window, "innerWidth", { value: 800, configurable: true });
      localStorage.setItem(FILE_TREE_WIDTH_STORAGE_KEY, "360");
      try {
        const backend = guideBackend();
        renderPanel({ call: backend.call });
        await openGuideFile();
        // 800 * 0.6 = 480；480 - 240 = 240 < 360。
        expect(sectionWidth()).toBe("480px");
        expect(fileTreeHost()!.style.width).toBe("240px");
      } finally {
        Object.defineProperty(window, "innerWidth", { value: origWidth, configurable: true });
      }
    });

    it("defaults to closed on mobile, opens a drawer overlay, and closes it after picking a file", async () => {
      const backend = guideBackend();
      renderPanel({ call: backend.call, isMobile: true });
      await openGuideFile();

      // 手机端默认收起目录树：没有分栏、没有抽屉。
      expect(fileTreeHost()!.className).toContain("hidden");
      expect(document.querySelector("[data-file-tree-drawer]")).toBeNull();
      expect(document.querySelector("[data-file-tree-backdrop]")).toBeNull();
      const toggle = document.querySelector<HTMLButtonElement>("[data-toggle-file-tree]")!;
      expect(toggle.getAttribute("aria-pressed")).toBe("false");

      // 打开目录树 → 抽屉 + 遮罩覆盖在内容区上。
      fireEvent.click(toggle);
      const drawer = document.querySelector<HTMLElement>("[data-file-tree-drawer]");
      expect(drawer).not.toBeNull();
      expect(drawer!.className).toContain("absolute");
      expect(document.querySelector("[data-file-tree-backdrop]")).not.toBeNull();

      // 点遮罩关闭抽屉。
      fireEvent.click(document.querySelector("[data-file-tree-backdrop]")!);
      expect(fileTreeHost()!.className).toContain("hidden");
      expect(document.querySelector("[data-file-tree-drawer]")).toBeNull();

      // 再次打开抽屉，点文件 → 打开文件并自动收起抽屉。
      fireEvent.click(document.querySelector<HTMLButtonElement>("[data-toggle-file-tree]")!);
      expect(document.querySelector("[data-file-tree-drawer]")).not.toBeNull();
      fireEvent.click(document.querySelector('[data-fs-path="docs/guide.md"]')!);
      await waitFor(() =>
        expect(screen.getByRole("heading", { level: 1, name: "Hello" })).toBeTruthy(),
      );
      expect(document.querySelector("[data-file-tree-drawer]")).toBeNull();
      expect(fileTreeHost()!.className).toContain("hidden");
    });

    it("falls back to the drawer layout on a narrow desktop viewport", async () => {
      const origWidth = window.innerWidth;
      Object.defineProperty(window, "innerWidth", { value: 500, configurable: true });
      try {
        const backend = guideBackend();
        renderPanel({ call: backend.call });
        await openGuideFile();
        // 500 * 0.6 = 300（下限 320）< 480 → 抽屉模式：选完文件后抽屉自动收起。
        expect(document.querySelector("[data-file-tree-drawer]")).toBeNull();
        expect(screen.queryByRole("separator", { name: "调整文件目录宽度" })).toBeNull();

        // 手动展开目录树 → 以抽屉覆盖，而不是硬挤左右双栏。
        fireEvent.click(document.querySelector<HTMLButtonElement>("[data-toggle-file-tree]")!);
        expect(document.querySelector("[data-file-tree-drawer]")).not.toBeNull();
        expect(document.querySelector("[data-file-tree-backdrop]")).not.toBeNull();
        expect(screen.queryByRole("separator", { name: "调整文件目录宽度" })).toBeNull();
      } finally {
        Object.defineProperty(window, "innerWidth", { value: origWidth, configurable: true });
      }
    });
  });
});

describe("ThreadDetailPanel side_chat tab", () => {
  it("opens side_chat from launcher card, keeps it mounted when switching tabs, and closes via tab close button", () => {
    const onOpenSideChat = vi.fn();
    const onCloseSideChat = vi.fn();
    const side: SideSession = {
      sideId: "side-1",
      parentId: "t1",
      hostKey: "local",
      status: "idle",
      items: [],
      draft: "keep me",
      usage: {
        total: { input: 0, output: 0, cache_creation: 0, cache_read: 0, reasoning: 0 },
        complete: true,
      },
      running: true,
      stopping: false,
      error: null,
      notice: null,
      closed: false,
    };

    renderPanel({
      sideChatEnabled: true,
      onOpenSideChat,
      onCloseSideChat,
      sideChatProps: {
        side,
        phase: "open",
        pendingSideQuote: null,
        onClearQuote: vi.fn(),
        onSubmit: vi.fn().mockResolvedValue(true),
        onStop: vi.fn(),
        draft: "keep me",
        onDraftChange: vi.fn(),
      },
    });

    // 1. 从启动器点「侧边聊天」卡片
    fireEvent.click(document.querySelector('[data-workspace-card="side_chat"]')!);
    expect(onOpenSideChat).toHaveBeenCalledTimes(1);
    const host = document.querySelector("[data-side-chat-pane-host]") as HTMLElement;
    expect(host).toBeTruthy();
    expect(host.className).not.toContain("hidden");
    expect(document.querySelector("[data-side-running-dot]")).toBeTruthy();

    // 2. 新开一个标签并切到「子 agent」：side_chat 保持挂载但 hidden
    fireEvent.click(screen.getByRole("button", { name: "新建标签页" }));
    fireEvent.click(document.querySelector('[data-workspace-card="subagents"]')!);
    expect(host.className).toContain("hidden");

    // 3. 点 side_chat 标签的关闭按钮触发 onCloseSideChat 并卸载宿主
    const sideTab = document.querySelector('[data-tab-kind="side_chat"]')!;
    const closeBtn = sideTab.querySelector("[data-tab-close]")!;
    fireEvent.click(closeBtn);
    expect(onCloseSideChat).toHaveBeenCalledTimes(1);
    expect(document.querySelector("[data-side-chat-pane-host]")).toBeNull();
  });
});
