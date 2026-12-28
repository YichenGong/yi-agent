/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, fireEvent, createEvent, cleanup, screen, act, waitFor } from "@testing-library/react";
import type { ComponentProps } from "react";
import { ThreadSidebar } from "./ThreadSidebar";
import { LONG_PRESS_MS } from "../lib/useLongPress";
import {
  PULL_START_DEADZONE_PX,
  PULL_THRESHOLD_PX,
  MIN_REFRESH_DURATION_MS,
} from "../lib/usePullToRefresh";
import {
  WorkspaceActionsProvider,
  useOptionalWorkspaceActions,
  type WorkspaceActions,
} from "../contexts/WorkspaceActionsContext";
import { DEFAULT_TAG_NAMES, resolveTagNames } from "../lib/threadTags";
import type { ThreadStatus, ThreadSummary, Workspace, WorkspaceGroup } from "../lib/protocol";
import {
  DEFAULT_SIDEBAR_WIDTH,
  MIN_SIDEBAR_WIDTH,
  MAX_SIDEBAR_WIDTH,
  SIDEBAR_WIDTH_STORAGE_KEY,
} from "../lib/sidebarWidth";
import {
  EXPANDED_WORKSPACES_STORAGE_KEY,
  saveExpandedWorkspaces,
} from "../lib/workspaceExpansion";

afterEach(() => {
  cleanup();
  localStorage.clear();
  // 兜底：个别用例（如"长按附属根小节头"）开了假定时器却没在本地复原，
  // 会把后续所有 describe 一起带进假时间，`await` 永远等不到定时器。
  vi.useRealTimers();
});

function thread(id: string, title: string, cwd: string, tag?: string): ThreadSummary {
  return { thread_id: id, cwd, model: "m", created_at: 0, updated_at: 0, title, tag };
}

function pinnedThread(id: string, title: string): ThreadSummary {
  return { thread_id: id, cwd: "/work/projA", model: "m", created_at: 0, updated_at: 0, title, pinned: true };
}

const groups: WorkspaceGroup[] = [
  {
    workspace: "/work/projA",
    exists: true,
    threads: [thread("1", "alpha-thread", "/work/projA")],
  },
  {
    workspace: "/work/projB",
    exists: false,
    threads: [thread("2", "beta-thread", "/work/projB")],
  },
];

function sidebarProps(overrides: Partial<ComponentProps<typeof ThreadSidebar>> = {}) {
  const props: ComponentProps<typeof ThreadSidebar> = {
    groups,
    workspaces: [],
    currentId: null,
    pinned: [],
    statuses: new Map(),
    unread: new Map(),
    onSelect: vi.fn(),
    onRename: vi.fn(),
    onDelete: vi.fn(),
    onFork: vi.fn(),
    onTogglePin: vi.fn(),
    onReorderPinned: vi.fn(),
    onNew: vi.fn(),
    onRemoveWorkspace: vi.fn(),
    onBrowse: vi.fn(),
    onOpenSettings: vi.fn(),
    onLinkFolder: vi.fn(),
    onUnlinkFolder: vi.fn(),
    tagNames: DEFAULT_TAG_NAMES,
    onSetTag: vi.fn(),
    onCreateGroup: vi.fn().mockResolvedValue(true),
    onUpdateGroup: vi.fn().mockResolvedValue(true),
    onSetGroupMembers: vi.fn().mockResolvedValue(true),
    onDeleteGroup: vi.fn().mockResolvedValue(true),
    onError: vi.fn(),
    ...overrides,
  };
  return props;
}

/**
 * 把 `groups` 里的 workspace 全部预置为展开态。
 *
 * 直接 `render(<ThreadSidebar .../>)` 的用例（不经过 `renderSidebar`）需要它来保留
 * 「挂载后就能看到会话行」的前提；专测冷启动语义的用例则不应调用。
 */
function seedAllExpanded(groups: WorkspaceGroup[]) {
  saveExpandedWorkspaces(new Set(groups.map((g) => g.workspace)));
}

/**
 * 渲染侧栏。
 *
 * 工作区默认收起后，既有大量「挂载后就能看到会话行」的用例会全部变红。故这里默认
 * 先把传入 `groups` 的 workspace 预置为展开态（仅在 `localStorage` 里还没有该键时
 * 写，避免覆盖用例自己准备的数据），让它们继续测各自关心的事。
 *
 * 专测冷启动语义的用例传 `{ seedExpanded: false }`：什么都不写，观察真实默认值。
 */
function renderSidebar(
  overrides: Partial<ComponentProps<typeof ThreadSidebar>> = {},
  options: { seedExpanded?: boolean } = {},
) {
  const props = sidebarProps(overrides);
  const { seedExpanded = true } = options;
  if (seedExpanded && localStorage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY) === null) {
    saveExpandedWorkspaces(new Set(props.groups.map((g) => g.workspace)));
  }
  return render(<ThreadSidebar {...props} />);
}

const newThreadTrigger = (container: HTMLElement) =>
  container.querySelector<HTMLButtonElement>('[data-sidebar-top] button')!;

/**
 * 取侧栏搜索输入框，必要时先展开。
 *
 * 桌面端搜索框默认收起（藏在 Workspaces 标题行的放大镜按钮后面），手机端则常驻
 * 展开。这里先看输入框是否已在 DOM 里：手机端直接拿到、**不点按钮**，因而「手机端
 * 默认展开」这条断言仍然是真断言；桌面端才点一次放大镜。所有原本直接 grab 输入框
 * 的用例都走这一个入口，避免在每个用例里重复「先展开」。
 */
function openSearchBox(): HTMLInputElement {
  const existing = screen.queryByLabelText("搜索会话") as HTMLInputElement | null;
  if (existing !== null) return existing;
  fireEvent.click(screen.getByLabelText("搜索开关"));
  return screen.getByLabelText("搜索会话") as HTMLInputElement;
}

describe("ThreadSidebar", () => {
  it("keeps the rename field open when Enter confirms an IME candidate", () => {
    const onRename = vi.fn();
    const { container } = renderSidebar({ onRename });

    fireEvent.doubleClick(screen.getByText("alpha-thread"));
    const field = container.querySelector<HTMLInputElement>("[data-rename-input]")!;
    fireEvent.change(field, { target: { value: "中文名" } });

    // macOS WKWebView rebuilds the committing keydown after tearing down the
    // composition: isComposing is false by then, keyCode is forced to 229.
    fireEvent.keyDown(field, { key: "Enter", keyCode: 229 });
    expect(onRename).not.toHaveBeenCalled();
    expect(container.querySelector("[data-rename-input]")).not.toBeNull();

    fireEvent.keyDown(field, { key: "Enter" });
    expect(onRename).toHaveBeenCalledWith("1", "中文名");
    expect(container.querySelector("[data-rename-input]")).toBeNull();
  });

  it("renders each group's basename and its thread rows", () => {
    const { container } = renderSidebar();
    expect(container.textContent).toContain("projA");
    expect(container.textContent).toContain("projB");
    expect(container.textContent).toContain("alpha-thread");
    expect(container.textContent).toContain("beta-thread");
  });

  it("marks a missing workspace while keeping its full path in the title", () => {
    const { container } = renderSidebar();
    const missing = container.querySelector('[title="/work/projB"]');
    expect(missing).not.toBeNull();
    expect(missing!.textContent).toContain("(missing)");

    const present = container.querySelector('[title="/work/projA"]');
    expect(present).not.toBeNull();
    expect(present!.textContent).not.toContain("(missing)");
  });

  it("hides a group's thread rows when collapsed and restores them on expand", () => {
    const { container } = renderSidebar();
    fireEvent.click(container.querySelector('[aria-label="Collapse"]')!);
    expect(container.textContent).not.toContain("alpha-thread");
    expect(container.textContent).toContain("beta-thread");

    fireEvent.click(container.querySelector('[aria-label="Expand"]')!);
    expect(container.textContent).toContain("alpha-thread");
  });

  it("calls onNew directly on the New-thread button without opening a workspace menu", () => {
    const onNew = vi.fn();
    const onBrowse = vi.fn();
    const workspaces: Workspace[] = [
      { path: "/a/alpha", exists: true },
      { path: "/b/beta", exists: false },
    ];
    const { container } = renderSidebar({ workspaces, onNew, onBrowse });
    const button = newThreadTrigger(container);
    expect(button.getAttribute("aria-haspopup")).toBeNull();
    expect(button.getAttribute("aria-expanded")).toBeNull();

    fireEvent.click(button);
    expect(onNew).toHaveBeenCalledTimes(1);
    expect(onNew).toHaveBeenCalledWith();
    expect(onBrowse).not.toHaveBeenCalled();
    expect(container.querySelector('[role="menu"]')).toBeNull();
  });

  it("calls onNew directly when there are no recent workspaces", () => {
    const onNew = vi.fn();
    const onBrowse = vi.fn();
    const { container } = renderSidebar({ workspaces: [], onNew, onBrowse });
    fireEvent.click(newThreadTrigger(container));
    expect(onNew).toHaveBeenCalledTimes(1);
    expect(onBrowse).not.toHaveBeenCalled();
  });

  it("calls onNew(workspace) from the group context menu New thread here item", () => {
    const onNew = vi.fn();
    const { container } = renderSidebar({ onNew });
    const header = container.querySelector<HTMLElement>("[data-ws-header]")!;
    fireEvent.keyDown(header, { key: "Enter" });
    const items = Array.from(
      container.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'),
    );
    const item = items.find((el) => el.textContent === "New thread here")!;
    fireEvent.click(item);
    expect(onNew).toHaveBeenCalledWith("/work/projA");
  });

  it("opens a group's context menu with the keyboard and closes it on Escape", () => {
    const { container } = renderSidebar();
    const header = container.querySelector<HTMLElement>("[data-ws-header]")!;
    expect(header.getAttribute("aria-expanded")).toBe("false");

    fireEvent.keyDown(header, { key: "Enter" });
    expect(header.getAttribute("aria-expanded")).toBe("true");
    const menu = container.querySelector('[role="menu"]');
    expect(menu).not.toBeNull();
    expect(menu!.textContent).toContain("New thread here");
    expect(menu!.textContent).toContain("Remove from list");

    fireEvent.keyDown(document, { key: "Escape" });
    expect(container.querySelector('[role="menu"]')).toBeNull();
    expect(header.getAttribute("aria-expanded")).toBe("false");
  });

  it("does not open the group menu when Enter/Space bubbles from the collapse caret", () => {
    const { container } = renderSidebar();
    const header = container.querySelector<HTMLElement>("[data-ws-header]")!;
    const caret = header.querySelector<HTMLButtonElement>('button[aria-label="Collapse"]')!;

    // jsdom does not perform Enter/Space button activation, so a keydown on the
    // caret reproduces exactly the bubble path the header handler must ignore.
    // Without the `e.target === e.currentTarget` guard the header would open the
    // group menu here — and in a real webview its preventDefault would also
    // swallow the caret's Enter activation, leaving no keyboard way to collapse.
    fireEvent.keyDown(caret, { key: "Enter" });
    expect(container.querySelector('[role="menu"]')).toBeNull();
    expect(header.getAttribute("aria-expanded")).toBe("false");

    fireEvent.keyDown(caret, { key: " " });
    expect(container.querySelector('[role="menu"]')).toBeNull();
    expect(header.getAttribute("aria-expanded")).toBe("false");

    // The caret's own activation (what a real Enter/Space would trigger) still
    // collapses the group.
    fireEvent.click(caret);
    expect(container.textContent).not.toContain("alpha-thread");
    expect(header.querySelector('button[aria-label="Expand"]')).not.toBeNull();
  });

  it("相邻文件夹分组之间留出空档", () => {
    const { container } = renderSidebar();
    const headers = Array.from(container.querySelectorAll<HTMLElement>("[data-ws-header]"));
    const wrappers = headers.map((h) => h.parentElement!);

    // 无空档时各分组容器直接相邻、上一条会话与下一个文件夹头紧贴，四个文件夹连成
    // 一整列，看不出边界。间距必须**只落在分组之间**：两个分组容器同属一个带
    // `space-y-2` 的父容器，故首个分组之前不会多出空白（`space-y-*` 只作用于兄弟
    // 之间），置顶分区与组之间的既有留白也不受影响。
    expect(wrappers).toHaveLength(2);
    expect(wrappers[0].parentElement).toBe(wrappers[1].parentElement);
    expect(wrappers[0].parentElement!.className.split(/\s+/)).toContain("space-y-2");
  });

  it("工作区标题大于会话行，且 Workspaces 小标题在工作区标题与会话行之间（参考稿字号层级）", () => {
    const { container } = renderSidebar();
    // jsdom 不加载 Tailwind，`getComputedStyle` 拿不到字号，故按类名折算。
    // 参考稿（home-page.css 2x 导出）：工作区目录名与导航项同档（主色 + 大一号），
    // Workspaces 小标题同档略灰，会话子项略小于工作区目录名，形成清晰的父子层级。
    const FONT_PX: Record<string, number> = {
      "text-xs": 12,
      "text-[13px]": 13,
      "text-sm": 14,
      "text-[15px]": 15,
      "text-base": 16,
    };
    const px = (el: HTMLElement) => {
      const cls = el.className.split(/\s+/).find((c) => c in FONT_PX);
      return cls === undefined ? NaN : FONT_PX[cls];
    };

    const sectionTitle = container.querySelector<HTMLElement>("[data-workspaces-header] span")!;
    const header = container.querySelector<HTMLElement>("[data-ws-header]")!;
    const row = container.querySelector<HTMLElement>("[data-group-row]")!;
    // 均须取到字号，否则比较没有意义（NaN 会误报通过）。
    expect(Number.isNaN(px(sectionTitle))).toBe(false);
    expect(Number.isNaN(px(header))).toBe(false);
    expect(Number.isNaN(px(row))).toBe(false);
    expect(px(header)).toBe(15);
    expect(px(sectionTitle)).toBe(14);
    expect(px(row)).toBe(13);
    expect(px(header)).toBeGreaterThan(px(row));
  });

  it("每个文件夹上方有一条分隔线", () => {
    const { container } = renderSidebar();
    const headers = Array.from(container.querySelectorAll<HTMLElement>("[data-ws-header]"));
    const wrappers = headers.map((h) => h.parentElement!);
    const list = wrappers[0].parentElement!;

    // 线必须画在**每个分组的上面**（`> * + *` 排除了第一个分组），而不是 `divide-y`
    // ——后者落在下一个兄弟的下边框上（实测：分组的上边框宽度 0px），线会跑到上一个
    // 分组的末尾、离文件夹头还隔着一个 8px 的间距，不是"文件夹上方那条线"。
    // 首个文件夹上方不加线，避免列表顶部多出一条悬空的线。颜色用语义 token。
    expect(wrappers[1].parentElement).toBe(list);
    const cls = list.className;
    expect(cls).toContain("[&>*+*]:border-t");
    expect(cls).toContain("[&>*+*]:border-line");
    expect(cls).not.toContain("divide-y");
  });

  it("renders a colour dot for a tagged thread and nothing for an untagged one", () => {
    const tagged: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [thread("1", "alpha-thread", "/work/projA", "red")],
      },
      {
        workspace: "/work/projB",
        exists: true,
        threads: [thread("2", "beta-thread", "/work/projB")],
      },
    ];
    const { container } = renderSidebar({ groups: tagged, tagNames: resolveTagNames({ red: "紧急" }) });
    const dots = container.querySelectorAll("[data-thread-tag]");
    expect(dots.length).toBe(1);
    expect(dots[0].getAttribute("data-thread-tag")).toBe("red");
    expect(dots[0].getAttribute("aria-label")).toBe("紧急");
    // 无标签的行不渲染任何色点节点。
    const row2 = container.querySelector('[data-thread-row="2"]')!;
    expect(row2.querySelector("[data-thread-tag]")).toBeNull();
    // 标题仍然渲染（色点不能顶掉标题）。
    expect(screen.getByText("beta-thread")).toBeTruthy();
  });

  it("does not render a dot for an invalid tag id", () => {
    const dirty: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [thread("1", "alpha-thread", "/work/projA", "chartreuse")],
      },
    ];
    const { container } = renderSidebar({ groups: dirty });
    expect(container.querySelector("[data-thread-tag]")).toBeNull();
  });

  it("opens the thread menu on right-click and applies a tag", () => {
    const onSetTag = vi.fn();
    const { container } = renderSidebar({ onSetTag });
    const row = container.querySelector<HTMLElement>('[data-thread-row="1"]')!;
    fireEvent.contextMenu(row);
    const menu = container.querySelector("[data-thread-menu]");
    expect(menu).toBeTruthy();
    fireEvent.click(screen.getByRole("menuitemradio", { name: "红" }));
    expect(onSetTag).toHaveBeenCalledWith("1", "red");
  });

  it("clears the tag from the menu", () => {
    const onSetTag = vi.fn();
    const { container } = renderSidebar({ onSetTag });
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-thread-row="1"]')!);
    fireEvent.click(screen.getByRole("menuitemradio", { name: "无标签" }));
    expect(onSetTag).toHaveBeenCalledWith("1", null);
  });

  it("offers 创建副本 in the thread menu and reports the id", () => {
    const onFork = vi.fn();
    const { container } = renderSidebar({ onFork });
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-thread-row="1"]')!);

    fireEvent.click(screen.getByRole("menuitem", { name: "创建副本" }));
    expect(onFork).toHaveBeenCalledWith("1");
  });

  it("closes the thread menu after 创建副本", () => {
    const { container } = renderSidebar({ onFork: vi.fn() });
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-thread-row="1"]')!);
    fireEvent.click(screen.getByRole("menuitem", { name: "创建副本" }));
    expect(container.querySelector('[data-thread-menu=""]')).toBeNull();
  });

  it("marks the current tag as checked", () => {
    const tagged: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [thread("1", "alpha-thread", "/work/projA", "blue")],
      },
    ];
    const { container } = renderSidebar({ groups: tagged });
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-thread-row="1"]')!);
    expect(screen.getByRole("menuitemradio", { name: "蓝" }).getAttribute("aria-checked")).toBe("true");
    expect(screen.getByRole("menuitemradio", { name: "红" }).getAttribute("aria-checked")).toBe("false");
    expect(screen.getByRole("menuitemradio", { name: "无标签" }).getAttribute("aria-checked")).toBe("false");
  });

  it("still opens the same menu on long-press in mobile", async () => {
    vi.useFakeTimers();
    try {
      const { container } = renderSidebar({ isMobile: true });
      const row = container.querySelector<HTMLElement>('[data-thread-row="1"]')!;
      fireEvent.pointerDown(row, { pointerId: 1, button: 0, clientX: 0, clientY: 0 });
      act(() => {
        vi.advanceTimersByTime(LONG_PRESS_MS + 10);
      });
      expect(container.querySelector("[data-thread-menu]")).toBeTruthy();
      // 同一份菜单：标签项也在。
      expect(screen.getByRole("menuitemradio", { name: "红" })).toBeTruthy();
    } finally {
      vi.useRealTimers();
    }
  });
  it("renders the full-bleed top header with drag strip, Yi-Agent brand, and rounded new-session button", () => {
    const { container } = renderSidebar();
    const topSection = container.querySelector<HTMLElement>("[data-sidebar-top]");
    expect(topSection).not.toBeNull();
    expect(topSection!.className).toContain("bg-panel-top");
    const dragStrip = topSection!.querySelector<HTMLElement>("[data-tauri-drag-region]");
    expect(dragStrip).not.toBeNull();
    expect(dragStrip!.className).toContain("app-titlebar");
    expect(screen.getByTestId("sidebar-brand").textContent?.trim()).toBe("Yi-Agent");
    const newBtn = screen.getByRole("button", { name: /new thread|新建会话/i });
    expect(newBtn.className).toContain("rounded-xl");
    expect(newBtn.className).toContain("text-center");
  });

  it("keeps the brand block clear of the top edge when the drag strip is hidden", () => {
    // 手机端 `.app-titlebar` 被 `display: none` 整条隐藏，品牌块上方那条 36px 的
    // 拖拽净空随之消失。品牌块若自己没有上内边距，`Yi-Agent` 就会贴着 `aside` 的
    // 安全区边缘（无刘海/横屏时 `env(safe-area-inset-top)` 为 0，等于完全贴顶）。
    // 因此上内边距不能由那条会被隐藏的拖拽条承担。
    const { container } = renderSidebar();
    const brand = screen.getByTestId("sidebar-brand");
    const block = brand.parentElement!;
    expect(block.className).toMatch(/(^|\s)pt-/);
    // 它仍然位于顶部区块内，且拖拽条仍是它的前一个兄弟。
    const top = container.querySelector<HTMLElement>("[data-sidebar-top]")!;
    expect(top.contains(block)).toBe(true);
    expect(top.firstElementChild?.className).toContain("app-titlebar");
  });
});

const aside = (container: HTMLElement) => container.querySelector("aside")!;

describe("ThreadSidebar width", () => {
  it("renders the drag handle with separator semantics", () => {
    const { container } = renderSidebar();
    const handle = container.querySelector('[role="separator"]')!;
    expect(handle).not.toBeNull();
    expect(handle.getAttribute("aria-orientation")).toBe("vertical");
  });

  it("defaults to the default width", () => {
    const { container } = renderSidebar();
    expect(aside(container).style.width).toBe(`${DEFAULT_SIDEBAR_WIDTH}px`);
  });

  it("restores the persisted width on mount", () => {
    localStorage.setItem(SIDEBAR_WIDTH_STORAGE_KEY, "320");
    const { container } = renderSidebar();
    expect(aside(container).style.width).toBe("320px");
  });
});

const handle = (container: HTMLElement) =>
  container.querySelector<HTMLElement>('[role="separator"]')!;

function drag(container: HTMLElement, toClientX: number, fromClientX = 0) {
  fireEvent.mouseDown(handle(container), { clientX: fromClientX });
  fireEvent.mouseMove(document, { clientX: toClientX });
  fireEvent.mouseUp(document);
}

describe("ThreadSidebar drag-resize", () => {
  afterEach(() => {
    document.body.style.cursor = "";
    document.body.style.userSelect = "";
  });

  it("grows the sidebar when dragging right", () => {
    const { container } = renderSidebar();
    drag(container, 100);
    expect(aside(container).style.width).toBe(`${DEFAULT_SIDEBAR_WIDTH + 100}px`);
  });

  it("clamps to MIN when dragging far left", () => {
    const { container } = renderSidebar();
    drag(container, -10000);
    expect(aside(container).style.width).toBe(`${MIN_SIDEBAR_WIDTH}px`);
  });

  it("clamps to MAX when dragging far right", () => {
    const { container } = renderSidebar();
    drag(container, 10000);
    expect(aside(container).style.width).toBe(`${MAX_SIDEBAR_WIDTH}px`);
  });

  it("stops resizing after mouseup", () => {
    const { container } = renderSidebar();
    drag(container, 50);
    fireEvent.mouseMove(document, { clientX: 400 });
    expect(aside(container).style.width).toBe(`${DEFAULT_SIDEBAR_WIDTH + 50}px`);
  });
});

describe("ThreadSidebar persistence", () => {
  it("saves the clamped width on mouseup", () => {
    const { container } = renderSidebar();
    drag(container, 10000); // clamps to MAX
    expect(localStorage.getItem(SIDEBAR_WIDTH_STORAGE_KEY)).toBe(String(MAX_SIDEBAR_WIDTH));
  });

  it("does not write during the drag (only on release)", () => {
    const { container } = renderSidebar();
    fireEvent.mouseDown(handle(container), { clientX: 0 });
    fireEvent.mouseMove(document, { clientX: 80 });
    expect(localStorage.getItem(SIDEBAR_WIDTH_STORAGE_KEY)).toBeNull();
    fireEvent.mouseUp(document);
    expect(localStorage.getItem(SIDEBAR_WIDTH_STORAGE_KEY)).toBe(
      String(DEFAULT_SIDEBAR_WIDTH + 80),
    );
  });

  it("restores a width dragged to MIN on the next mount", () => {
    const first = renderSidebar();
    drag(first.container, -10000);
    first.unmount();
    const second = renderSidebar();
    expect(aside(second.container).style.width).toBe(`${MIN_SIDEBAR_WIDTH}px`);
  });
});

describe("ThreadSidebar drag hygiene", () => {
  afterEach(() => {
    document.body.style.cursor = "";
    document.body.style.userSelect = "";
  });

  it("sets the body cursor during a drag and restores it on release", () => {
    const { container } = renderSidebar();
    fireEvent.mouseDown(handle(container), { clientX: 0 });
    expect(document.body.style.cursor).toBe("col-resize");
    fireEvent.mouseUp(document);
    expect(document.body.style.cursor).toBe("");
  });

  it("cleans up listeners and cursor when unmounted mid-drag", () => {
    const { container, unmount } = renderSidebar();
    fireEvent.mouseDown(handle(container), { clientX: 0 });
    unmount();
    expect(document.body.style.cursor).toBe("");
    // A stray move after unmount must not throw or resurrect the drag.
    expect(() => fireEvent.mouseMove(document, { clientX: 9999 })).not.toThrow();
    expect(document.body.style.cursor).toBe("");
  });

  it("does not leave the cursor stuck after a second mousedown mid-drag", () => {
    const { container } = renderSidebar();
    fireEvent.mouseDown(handle(container), { clientX: 0 });
    fireEvent.mouseDown(handle(container), { clientX: 10 });
    fireEvent.mouseUp(document);
    expect(document.body.style.cursor).toBe("");
  });

  it("ends the drag and persists the width when the window blurs", () => {
    const { container } = renderSidebar();
    fireEvent.mouseDown(handle(container), { clientX: 0 });
    fireEvent.mouseMove(document, { clientX: 80 });
    fireEvent.blur(window);
    expect(document.body.style.cursor).toBe("");
    expect(localStorage.getItem(SIDEBAR_WIDTH_STORAGE_KEY)).toBe(
      String(DEFAULT_SIDEBAR_WIDTH + 80),
    );
  });
});

describe("ThreadSidebar status", () => {
  it("shows a spinning badge for a running thread", () => {
    const { container } = renderSidebar({ statuses: new Map([["1", "running"]]) });
    const badge = container.querySelector('[aria-label="Thread status"]')!;
    expect(badge.getAttribute("data-status")).toBe("running");
    // jsdom has no Web Animations API, so we fall back to the CSS `animate-spin`.
    // (Where WAAPI exists the spin is driven by `useSpinPhase` instead; see the
    // reorder test below.)
    expect(typeof Element.prototype.animate).toBe("undefined");
    expect(badge.className).toContain("animate-spin");
  });

  it("drives the spin with WAAPI (no CSS class) when the API is available", () => {
    const created: Element[] = [];
    (Element.prototype as unknown as { animate?: unknown }).animate = function (this: Element) {
      created.push(this);
      return { currentTime: 0, cancel() {} } as unknown as Animation;
    };
    try {
      const { container } = renderSidebar({ statuses: new Map([["1", "running"]]) });
      const badge = container.querySelector('[aria-label="Thread status"]')!;
      expect(created).toContain(badge);
      // Exactly one driver: the WAAPI animation, not also the CSS class.
      expect(badge.className).not.toContain("animate-spin");
    } finally {
      delete (Element.prototype as unknown as { animate?: unknown }).animate;
    }
  });

  it("shows an amber badge for an awaiting-approval thread", () => {
    const { container } = renderSidebar({ statuses: new Map([["1", "awaiting_approval"]]) });
    const badge = container.querySelector('[aria-label="Thread status"]')!;
    expect(badge.getAttribute("data-status")).toBe("awaiting_approval");
    expect(badge.className).toContain("bg-amber-400");
    // The badge keeps rotating across states (the animation is not dropped and
    // re-added, which would restart it): the CSS fallback class stays applied.
    expect(badge.className).toContain("animate-spin");
  });

  it("shows an unread dot and clears it when the thread is current", () => {
    const { container } = renderSidebar({
      unread: new Map([["1", "completed"]]),
      currentId: null,
    });
    expect(container.querySelector('[aria-label="Unread"]')).not.toBeNull();

    const shown = renderSidebar({ unread: new Map([["1", "completed"]]), currentId: "1" });
    expect(shown.container.querySelector('[aria-label="Unread"]')).toBeNull();
  });

  it("allows selecting a thread while another one is running", () => {
    const onSelect = vi.fn();
    renderSidebar({
      statuses: new Map([["1", "running"]]),
      onSelect,
    });
    fireEvent.click(screen.getByText("beta-thread"));
    expect(onSelect).toHaveBeenCalledWith("2");
  });

  it("colors the unread dot by the turn outcome", () => {
    const completed = renderSidebar({
      unread: new Map([["1", "completed"]]),
      currentId: null,
    });
    expect(completed.container.querySelector('[aria-label="Unread"]')!.className).toContain(
      "bg-blue-400",
    );

    const failed = renderSidebar({ unread: new Map([["1", "failed"]]), currentId: null });
    expect(failed.container.querySelector('[aria-label="Unread"]')!.className).toContain(
      "bg-red-400",
    );

    const interrupted = renderSidebar({
      unread: new Map([["1", "interrupted"]]),
      currentId: null,
    });
    expect(interrupted.container.querySelector('[aria-label="Unread"]')!.className).toContain(
      "bg-fg-muted",
    );
  });

  it("shows the interrupted dot from server has_interrupted_turn even when selected", () => {
    const interruptedThread: ThreadSummary = {
      ...thread("1", "alpha-thread", "/work/projA"),
      has_interrupted_turn: true,
    };
    const interruptedGroups: WorkspaceGroup[] = [
      { workspace: "/work/projA", exists: true, threads: [interruptedThread] },
    ];
    // 当前选中的会话：未读点会被过滤，但中断点必须照常显示。
    const { container } = renderSidebar({ groups: interruptedGroups, currentId: "1" });
    const dot = container.querySelector('[data-testid="thread-interrupted-dot"]')!;
    expect(dot).not.toBeNull();
    expect(dot.getAttribute("title")).toBe("上次任务意外中断");
    expect(dot.getAttribute("aria-label")).toBe("上次任务意外中断");
    expect(dot.className).toContain("bg-amber-500");
  });

  it("shows the interrupted dot from the client-side set when idle only", () => {
    const fromSet = renderSidebar({
      clientInterrupted: new Set(["1"]),
      statuses: new Map([["1", "idle"]]),
      currentId: null,
    });
    expect(fromSet.container.querySelector('[data-testid="thread-interrupted-dot"]')).not.toBeNull();

    const running = renderSidebar({
      clientInterrupted: new Set(["1"]),
      statuses: new Map([["1", "running"]]),
    });
    expect(running.container.querySelector('[data-testid="thread-interrupted-dot"]')).toBeNull();

    const awaiting = renderSidebar({
      clientInterrupted: new Set(["1"]),
      statuses: new Map([["1", "awaiting_approval"]]),
    });
    expect(awaiting.container.querySelector('[data-testid="thread-interrupted-dot"]')).toBeNull();
  });

  it("does not show the interrupted dot for an untouched idle thread", () => {
    const { container } = renderSidebar({
      statuses: new Map([["1", "idle"]]),
      clientInterrupted: new Set(),
    });
    expect(container.querySelector('[data-testid="thread-interrupted-dot"]')).toBeNull();
  });

  it("keeps the running badge mounted across a status flip", () => {
    const props = sidebarProps({ statuses: new Map([["1", "running"]]) });
    seedAllExpanded(props.groups);
    const { container, rerender } = render(<ThreadSidebar {...props} />);
    const running = container.querySelector('[aria-label="Thread status"]')!;
    expect(running).not.toBeNull();

    // A tool call asks for approval, then the user allows it: running →
    // awaiting_approval → running. Unmounting the badge in between restarts its
    // CSS animation, which reads as "plays a short segment then loops".
    rerender(<ThreadSidebar {...props} statuses={new Map([["1", "awaiting_approval"]])} />);
    expect(container.querySelector('[aria-label="Thread status"]')!.getAttribute("data-status")).toBe(
      "awaiting_approval",
    );

    rerender(<ThreadSidebar {...props} statuses={new Map([["1", "running"]])} />);
    expect(container.querySelector('[aria-label="Thread status"]')).toBe(running);
  });

  it("does not restart the running badge's animation when the list reorders", () => {
    // Root cause of the "回退" (rewind): the sidebar is server-sorted by
    // `updated_at` desc, so when any thread's `updated_at` bumps this row is MOVED
    // in the DOM (React applies a keyed reorder as `insertBefore`). A CSS animation
    // restarts from `currentTime = 0` on any such move — snapping the ring back to
    // 12 o'clock — while a Web-Animations animation does not. We drive the spin
    // with WAAPI, so a reorder must not create a new animation.
    const created: { el: Element; currentTime: number }[] = [];
    (Element.prototype as unknown as { animate?: unknown }).animate = function (this: Element) {
      const rec = { el: this, currentTime: 0 };
      created.push(rec);
      return {
        get currentTime() {
          return rec.currentTime;
        },
        set currentTime(v: number) {
          rec.currentTime = v;
        },
        cancel() {},
      } as unknown as Animation;
    };
    try {
      const props = sidebarProps({
        groups: [
          {
            workspace: "/work/projA",
            exists: true,
            threads: [thread("1", "alpha-thread", "/work/projA"), thread("3", "gamma-thread", "/work/projA")],
          },
        ],
        statuses: new Map([["1", "running"]]),
      });
      seedAllExpanded(props.groups);
      const { container, rerender } = render(<ThreadSidebar {...props} />);
      const badge = container.querySelector('[aria-label="Thread status"]')!;
      expect(badge).not.toBeNull();
      // Scope to the badge's own animation: the footer's running-session indicator
      // spins too (a different element, so its own animation), and this test is
      // about the badge's timeline surviving a row move.
      const badgeAnims = created.filter((c) => c.el === badge);
      expect(badgeAnims).toHaveLength(1);

      // The server now returns the other thread first (its `updated_at` bumped).
      rerender(
        <ThreadSidebar
          {...props}
          groups={[
            {
              workspace: "/work/projA",
              exists: true,
              threads: [thread("3", "gamma-thread", "/work/projA"), thread("1", "alpha-thread", "/work/projA")],
            },
          ]}
        />,
      );

      // The row was moved (order flipped) but the badge element is the same node
      // and NO new animation was started — the timeline survived the reorder.
      expect(container.querySelector('[aria-label="Thread status"]')).toBe(badge);
      expect(created.filter((c) => c.el === badge)).toHaveLength(1);
    } finally {
      delete (Element.prototype as unknown as { animate?: unknown }).animate;
    }
  });

  it("renders no status badge for an idle thread", () => {
    const { container } = renderSidebar({ statuses: new Map([["1", "idle"]]) });
    expect(container.querySelector('[aria-label="Thread status"]')).toBeNull();
  });
});

/**
 * 驱动会话分组：`driver_ref` 非空的会话由某个插件驱动，宿主只认这个字段本身，
 * 不知道也不该知道是哪个插件。
 */
const driverGroups: WorkspaceGroup[] = [
  { workspace: "/proj", exists: true, threads: [thread("b1", "plain-thread", "/proj")] },
];

describe("ThreadSidebar 驱动会话", () => {
  it("把驱动会话收进默认折叠的小节，展开后可见", () => {
    const withCard: WorkspaceGroup[] = [
      {
        workspace: "/proj",
        exists: true,
        threads: [
          thread("t-plain", "plain-thread", "/proj"),
          { ...thread("t-card", "driven · card-1", "/proj"), driver_ref: "card-1", driver_project: "/proj" },
        ],
      },
    ];
    const { container } = renderSidebar({ groups: withCard });

    // 小节存在，但默认折叠 → 看板会话不可见，普通行仍在。
    expect(screen.getByLabelText("看板会话")).toBeTruthy();
    expect(container.textContent).not.toContain("driven · card-1");
    expect(container.textContent).toContain("plain-thread");

    fireEvent.click(screen.getByLabelText("看板会话"));
    expect(container.textContent).toContain("driven · card-1");
  });

  it("看板会话标题与直属会话行左对齐，看板会话行再多缩进一档", () => {
    const withCard: WorkspaceGroup[] = [
      {
        workspace: "/proj",
        exists: true,
        threads: [
          thread("t-plain", "plain-thread", "/proj"),
          { ...thread("t-card", "driven · card-1", "/proj"), driver_ref: "card-1", driver_project: "/proj" },
        ],
      },
    ];
    const { container } = renderSidebar({ groups: withCard });
    const toggle = screen.getByLabelText("看板会话");
    expect(toggle.className).toContain("pl-7");
    fireEvent.click(toggle);

    const rows = Array.from(container.querySelectorAll("[data-group-row]"));
    const plain = rows.find((r) => r.textContent!.includes("plain-thread"))!;
    const card = rows.find((r) => r.textContent!.includes("driven · card-1"))!;
    // 直属行 pl-7（与看板入口、看板会话标题齐平）；看板会话行 pl-10，多缩进一档。
    expect(plain.className).toContain("pl-7");
    expect(card.className).toContain("pl-10");
  });

  it("没有驱动会话时不渲染该小节", () => {
    const { container } = renderSidebar({ groups: driverGroups });
    expect(container.querySelector('[aria-label="看板会话"]')).toBeNull();
    expect(container.textContent).toContain("plain-thread");
  });

  it("驱动会话照常出现在置顶区", () => {
    // 置顶区分流不经过项目组，宿主不该因为它由插件驱动就把它藏起来。
    const card = { ...thread("t-card", "driven · card-1", "/proj"), driver_ref: "card-1", pinned: true };
    const { container } = renderSidebar({ groups: driverGroups, pinned: [card] });
    expect(container.textContent).toContain("driven · card-1");
  });
});

describe("ThreadSidebar pinned section", () => {
  it("renders pinned threads in the Pinned section, in the given order", () => {
    const { container } = renderSidebar({ pinned: [pinnedThread("9", "pinned-nine"), pinnedThread("8", "pinned-eight")] });
    expect(container.textContent).toContain("Pinned");
    const rows = Array.from(container.querySelectorAll("[data-pinned-row]"));
    expect(rows.map((r) => r.textContent)).toEqual([
      expect.stringContaining("pinned-nine"),
      expect.stringContaining("pinned-eight"),
    ]);
  });

  it("hides pinned threads from their workspace group", () => {
    const groups: WorkspaceGroup[] = [
      { workspace: "/work/projA", exists: true, threads: [thread("1", "alpha", "/work/projA"), pinnedThread("9", "pin-a")] },
    ];
    const { container } = renderSidebar({ groups, pinned: [pinnedThread("9", "pin-a")] });
    const groupRows = Array.from(container.querySelectorAll("[data-group-row]")).map((r) => r.textContent!);
    expect(groupRows.some((t) => t.includes("pin-a"))).toBe(false);
    expect(groupRows.some((t) => t.includes("alpha"))).toBe(true);
  });

  it("does not render a Pinned section when there are no pinned threads", () => {
    const { container } = renderSidebar({ pinned: [] });
    expect(container.textContent).not.toContain("Pinned");
  });

  it("toggles pin on button click without selecting the thread", () => {
    const onTogglePin = vi.fn();
    const onSelect = vi.fn();
    const { container } = renderSidebar({ groups, onTogglePin, onSelect });
    const btn = container.querySelector<HTMLButtonElement>('[aria-label="Pin thread"]')!;
    fireEvent.click(btn);
    expect(onTogglePin).toHaveBeenCalledWith("1", true);
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("shows a lit pin button on an already-pinned row", () => {
    const onTogglePin = vi.fn();
    const { container } = renderSidebar({
      pinned: [pinnedThread("9", "pin-a")],
      onTogglePin,
    });
    // 分组里 alpha-thread 未置顶 → 该行是 "Pin thread";置顶行是 "Unpin thread"。
    const lit = container.querySelector<HTMLButtonElement>('[aria-label="Unpin thread"]')!;
    expect(lit.getAttribute("aria-pressed")).toBe("true");
    // 未置顶的行（默认 fixtures 里的 alpha/beta）仍提供可点的 "Pin thread"。
    expect(container.querySelectorAll('[aria-label="Pin thread"]')).toHaveLength(2);
    // 置顶状态在同一时刻只能有一处点亮：只有置顶行是 aria-pressed="true"。
    expect(container.querySelectorAll('[aria-pressed="true"]')).toHaveLength(1);
    fireEvent.click(lit);
    expect(onTogglePin).toHaveBeenCalledWith("9", false);
  });

  it("reorders pinned threads on drop", () => {
    const onReorderPinned = vi.fn();
    const { container } = renderSidebar({
      pinned: [pinnedThread("9", "nine"), pinnedThread("8", "eight")],
      onReorderPinned,
    });
    const rows = container.querySelectorAll<HTMLElement>("[data-pinned-row]");
    // 把第一行拖到第二行位置（指针拖拽，见 `dragOrigin` 的注释）。
    fireEvent.pointerDown(rows[0], { clientX: 10, clientY: 10, button: 0, pointerId: 1 });
    fireEvent.pointerMove(window, { clientX: 24, clientY: 10, pointerId: 1 });
    fireEvent.pointerEnter(rows[1], { pointerId: 1 });
    // 悬停期间要有可见的落点指示线，否则用户看不到会落到哪儿。
    expect(container.querySelector("[data-pin-drop-indicator]")).not.toBeNull();
    fireEvent.pointerUp(window, { pointerId: 1 });
    expect(onReorderPinned).toHaveBeenCalledWith(["8", "9"]);
  });

  it("does not reorder when a pinned row is dropped on itself", () => {
    const onReorderPinned = vi.fn();
    const { container } = renderSidebar({
      pinned: [pinnedThread("9", "nine"), pinnedThread("8", "eight")],
      onReorderPinned,
    });
    const rows = container.querySelectorAll<HTMLElement>("[data-pinned-row]");
    fireEvent.dragStart(rows[0]);
    fireEvent.dragOver(rows[0]);
    fireEvent.drop(rows[0]);
    expect(onReorderPinned).not.toHaveBeenCalled();
  });

  it("collapses and expands the pinned section from its caret", () => {
    const { container } = renderSidebar({ pinned: [pinnedThread("9", "nine")] });
    fireEvent.click(container.querySelector('[aria-label="Collapse pinned"]')!);
    expect(container.querySelectorAll("[data-pinned-row]")).toHaveLength(0);
    // 折叠是局部的:工作区分组不受影响。
    expect(container.textContent).toContain("alpha-thread");

    fireEvent.click(container.querySelector('[aria-label="Expand pinned"]')!);
    expect(container.querySelectorAll("[data-pinned-row]")).toHaveLength(1);
  });

  it("renders neither a pin button nor a drag start on the row being renamed", () => {
    const { container } = renderSidebar({ pinned: [pinnedThread("9", "nine")] });
    fireEvent.doubleClick(screen.getByText("nine"));
    const row = container.querySelector<HTMLElement>("[data-pinned-row]")!;
    expect(row.querySelector("[aria-label=\"Unpin thread\"]")).toBeNull();
    expect(row.querySelector("[aria-label=\"Pin thread\"]")).toBeNull();
    // 重命名中的行不起手拖拽：按下后移动不会高亮任何落点。
    fireEvent.pointerDown(row, { clientX: 10, clientY: 10, button: 0, pointerId: 1 });
    fireEvent.pointerMove(window, { clientX: 40, clientY: 10, pointerId: 1 });
    expect(document.querySelector("[data-pin-drop-indicator]")).toBeNull();
  });

  it("lets group rows start a drag but never reorders them on drop", () => {
    // 非置顶行可起手拖拽——但只为「拖进/拖出组」，不参与置顶区排序。
    // 因此这里锁两件事：能起手，且落到另一行上不会调用 onReorderPinned。
    const onReorderPinned = vi.fn();
    const dragGroups: WorkspaceGroup[] = [
      {
        workspace: "/w",
        exists: true,
        threads: [thread("1", "a", "/w"), thread("2", "b", "/w")],
      },
    ];
    const { container } = renderSidebar({ groups: dragGroups, onReorderPinned });
    const rows = container.querySelectorAll<HTMLElement>("[data-group-row]");
    expect(rows.length).toBeGreaterThan(1);
    // 整行可起手（进/出组的手势），但落到另一行上不会触发置顶重排。
    fireEvent.pointerDown(rows[0], { clientX: 10, clientY: 10, button: 0, pointerId: 1 });
    fireEvent.pointerMove(window, { clientX: 24, clientY: 10, pointerId: 1 });
    fireEvent.pointerEnter(rows[1], { pointerId: 1 });
    fireEvent.pointerUp(window, { pointerId: 1 });
    expect(onReorderPinned).not.toHaveBeenCalled();
  });

  it("offers a settings button in the footer", () => {
    const onOpenSettings = vi.fn();
    renderSidebar({ onOpenSettings });
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    expect(onOpenSettings).toHaveBeenCalledTimes(1);
  });

  it("anchors the footer to the shared footer height token with a top divider", () => {
    const { container } = renderSidebar();
    const footer = container.querySelector<HTMLElement>("[data-sidebar-footer]");
    expect(footer).not.toBeNull();
    const tokens = footer!.className.split(/\s+/);
    expect(tokens).toContain("border-t");
    expect(tokens).toContain("border-line");
    expect(tokens).toContain("h-[var(--app-footer-height)]");
    expect(tokens).toContain("shrink-0");
  });

  it("shows the running-session count beside the settings button", () => {
    const statuses = new Map<string, ThreadStatus>([
      ["1", "running"],
      ["2", "awaiting_approval"],
      ["3", "running"],
    ]);
    renderSidebar({ statuses });

    // 只数 running(2 条),审批中的那条不计。
    expect(screen.getByRole("status")).toBeTruthy();
    expect(screen.getByText("2 个会话运行中")).toBeTruthy();
    // 齿轮仍在(新胶囊没有把它挤掉)。
    expect(screen.getByRole("button", { name: "设置" })).toBeTruthy();
  });

  it("renders no running-session indicator when nothing is running", () => {
    renderSidebar({ statuses: new Map([["1", "idle"]]) });

    expect(screen.queryByRole("status")).toBeNull();
    expect(screen.getByRole("button", { name: "设置" })).toBeTruthy();
  });

  it("marks the running-session count as possibly stale when offline", () => {
    renderSidebar({
      statuses: new Map([["1", "running"]]),
      statusStale: true,
    });

    expect(screen.getByTitle("1 个会话运行中（可能过期）")).toBeTruthy();
  });

  it("stays static when only main sessions are running (no subagents)", () => {
    vi.useFakeTimers();
    try {
      const statuses = new Map<string, ThreadStatus>([
        ["1", "running"],
        ["2", "running"],
      ]);
      renderSidebar({ statuses, runningSubagents: 0 });

      expect(screen.getByText("2 个会话运行中")).toBeTruthy();
      expect(screen.queryByText(/智能体运行中/)).toBeNull();
      act(() => {
        vi.advanceTimersByTime(9000);
      });
      expect(screen.getByText("2 个会话运行中")).toBeTruthy();
      expect(screen.queryByText(/智能体运行中/)).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("shows only the agents label when only subagents are running", () => {
    renderSidebar({
      statuses: new Map([["1", "idle"]]),
      runningSubagents: 3,
    });

    const status = screen.getByRole("status");
    expect(status.getAttribute("aria-label")).toBe("3 个智能体运行中");
    expect(screen.getByText("3 个智能体运行中")).toBeTruthy();
  });

  it("alternates between session count and total agent count every 3 seconds", () => {
    vi.useFakeTimers();
    try {
      const statuses = new Map<string, ThreadStatus>([
        ["1", "running"],
        ["2", "running"],
      ]);
      const { container } = renderSidebar({ statuses, runningSubagents: 3 });

      const status = screen.getByRole("status");
      expect(status.getAttribute("aria-label")).toBe("2 个会话运行中，共 5 个智能体运行中");
      expect(screen.getByText("2 个会话运行中")).toBeTruthy();

      // 3000ms triggers moving phase (both current and next row rendered)
      act(() => {
        vi.advanceTimersByTime(3000);
      });
      const track = container.querySelector("[data-sidebar-marquee-track]")!;
      expect(track.textContent).toContain("2 个会话运行中");
      expect(track.textContent).toContain("5 个智能体运行中");

      // Completing transition lands on second item
      fireEvent.transitionEnd(track);
      expect(screen.getByText("5 个智能体运行中")).toBeTruthy();

      // Hover pauses rotation
      fireEvent.mouseEnter(status);
      act(() => {
        vi.advanceTimersByTime(6000);
      });
      expect(screen.getByText("5 个智能体运行中")).toBeTruthy();

      // Mouse leave resumes rotation back to first item
      fireEvent.mouseLeave(status);
      act(() => {
        vi.advanceTimersByTime(3000 + 360);
      });
      expect(screen.getByText("2 个会话运行中")).toBeTruthy();
    } finally {
      vi.useRealTimers();
    }
  });

  it("resumes rotation after a hover-pause that coincided with rotation stopping", () => {
    vi.useFakeTimers();
    try {
      const running = new Map<string, ThreadStatus>([
        ["1", "running"],
        ["2", "running"],
      ]);
      const { rerender } = render(<ThreadSidebar {...sidebarProps({ statuses: running, runningSubagents: 3 })} />);

      act(() => {
        vi.advanceTimersByTime(3000);
      });
      fireEvent.transitionEnd(screen.getByText("2 个会话运行中").parentElement!);
      expect(screen.getByText("5 个智能体运行中")).toBeTruthy();

      // Hover pauses, then subagents finish: rotating drops true -> false while paused.
      fireEvent.mouseEnter(screen.getByRole("status"));
      rerender(<ThreadSidebar {...sidebarProps({ statuses: running, runningSubagents: 0 })} />);
      expect(screen.getByText("2 个会话运行中")).toBeTruthy();
      expect(screen.queryByText(/智能体运行中/)).toBeNull();

      // Subagents return. If `paused` had latched, the marquee would stay frozen on
      // the first row forever; it must rotate again after one interval.
      rerender(<ThreadSidebar {...sidebarProps({ statuses: running, runningSubagents: 3 })} />);
      act(() => {
        vi.advanceTimersByTime(3000);
      });
      const track = document.querySelector("[data-sidebar-marquee-track]")!;
      expect(track.textContent).toContain("2 个会话运行中");
      expect(track.textContent).toContain("5 个智能体运行中");
    } finally {
      vi.useRealTimers();
    }
  });

  it("spawns a ripple at the pointer position on the New-thread button", () => {
    const { container } = renderSidebar({
      workspaces: [{ path: "/a/alpha", exists: true }],
    });
    const button = newThreadTrigger(container);

    // jsdom 的 getBoundingClientRect 恒为 0，因此换算后的相对坐标就等于 clientX/Y。
    fireEvent.pointerDown(button, { clientX: 12, clientY: 7 });

    const ripples = button.querySelectorAll("[data-ripple]");
    expect(ripples).toHaveLength(1);
    const ripple = ripples[0] as HTMLElement;
    expect(ripple.style.left).toBe("12px");
    expect(ripple.style.top).toBe("7px");
  });

  it("removes a ripple after its animation ends", () => {
    const { container } = renderSidebar({
      workspaces: [{ path: "/a/alpha", exists: true }],
    });
    const button = newThreadTrigger(container);
    fireEvent.pointerDown(button, { clientX: 4, clientY: 4 });

    const ripple = button.querySelector("[data-ripple]")!;
    fireEvent.animationEnd(ripple);
    expect(button.querySelector("[data-ripple]")).toBeNull();
  });

  it("keeps the click behaviour intact alongside the ripple", () => {
    const onNew = vi.fn();
    const { container } = renderSidebar({ workspaces: [], onNew });
    const button = newThreadTrigger(container);

    // 点击直接调 onNew（草稿态由上层处理目录选择），涟漪不改变这条路径。
    fireEvent.pointerDown(button, { clientX: 2, clientY: 2 });
    fireEvent.click(button);
    expect(onNew).toHaveBeenCalledTimes(1);
    expect(button.querySelectorAll("[data-ripple]")).toHaveLength(1);
  });
});

/**
 * 手机端长按（= 右键）。落点由 hook 委托判定，故这里直接对行/组头做 pointerdown，
 * 再用 fake timers 推过阈值。
 *
 * 推进必须用 `act(async () => await vi.advanceTimersByTimeAsync(...))`：同步的
 * `advanceTimersByTime` 不 flush React 更新，会看到菜单还没渲染。
 */
async function longPress(el: Element) {
  await act(async () => {
    fireEvent.pointerDown(el, { clientX: 5, clientY: 5, button: 0 });
    await vi.advanceTimersByTimeAsync(LONG_PRESS_MS);
  });
}

describe("ThreadSidebar 手机长按", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("长按会话行打开会话菜单且不选中会话", async () => {
    vi.useFakeTimers();
    const onSelect = vi.fn();
    const { container } = renderSidebar({ isMobile: true, onSelect });

    await longPress(screen.getByText("alpha-thread"));

    expect(container.querySelector('[data-thread-menu=""]')).not.toBeNull();
    expect(screen.getByText("重命名")).toBeTruthy();
    expect(screen.getByText("删除")).toBeTruthy();
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("长按会话行的「重命名」进入编辑态", async () => {
    vi.useFakeTimers();
    const { container } = renderSidebar({ isMobile: true });

    await longPress(screen.getByText("alpha-thread"));
    fireEvent.click(screen.getByText("重命名"));

    expect(container.querySelector("[data-rename-input]")).not.toBeNull();
    expect(container.querySelector('[data-thread-menu=""]')).toBeNull();
  });

  it("长按会话行的「置顶」切换置顶，且不选中会话", async () => {
    vi.useFakeTimers();
    const onTogglePin = vi.fn();
    const onSelect = vi.fn();
    renderSidebar({ isMobile: true, onTogglePin, onSelect });

    await longPress(screen.getByText("alpha-thread"));
    fireEvent.click(screen.getByText("置顶"));

    expect(onTogglePin).toHaveBeenCalledWith("1", true);
    // 菜单渲染在行 div 内部，而行 div 自己 onClick=onSelect；点菜单项不能连带选中。
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("已置顶的行菜单显示「取消置顶」", async () => {
    vi.useFakeTimers();
    const onTogglePin = vi.fn();
    renderSidebar({ isMobile: true, pinned: [pinnedThread("9", "pin-a")], onTogglePin });

    await longPress(screen.getByText("pin-a"));
    fireEvent.click(screen.getByText("取消置顶"));

    expect(onTogglePin).toHaveBeenCalledWith("9", false);
  });

  it("长按会话行的「删除」调用 onDelete", async () => {
    // 组件的「删除」菜单项直调 onDelete；「删前确认」在 App.tsx 的 deleteThread 里
    // （服务端答 needs_confirmation 时才 window.confirm），由 App.test.tsx 覆盖。
    vi.useFakeTimers();
    const onDelete = vi.fn();
    renderSidebar({ isMobile: true, onDelete });

    await longPress(screen.getByText("alpha-thread"));
    fireEvent.click(screen.getByText("删除"));

    expect(onDelete).toHaveBeenCalledWith("1");
  });

  it("点 backdrop 关闭会话菜单且不选中会话", async () => {
    vi.useFakeTimers();
    const onSelect = vi.fn();
    const { container } = renderSidebar({ isMobile: true, onSelect });

    await longPress(screen.getByText("alpha-thread"));
    expect(container.querySelector('[data-thread-menu=""]')).not.toBeNull();

    // 用标记选择 backdrop：它同时锁住「backdrop 存在该标记」这条契约。
    // 缺了标记，行上的吞 click 会把这次点击一起吞掉，菜单关不掉。
    fireEvent.click(container.querySelector("[data-thread-menu-overlay]")!);

    expect(container.querySelector('[data-thread-menu=""]')).toBeNull();
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("长按组头打开工作区菜单", async () => {
    vi.useFakeTimers();
    const { container } = renderSidebar({ isMobile: true });

    const header = container.querySelector<HTMLElement>("[data-ws-header]")!;
    await longPress(header);

    const menu = container.querySelector('[role="menu"]');
    expect(menu).not.toBeNull();
    expect(menu!.textContent).toContain("New thread here");
    expect(menu!.textContent).toContain("Remove from list");
  });

  it("Escape 关闭会话菜单", async () => {
    vi.useFakeTimers();
    const { container } = renderSidebar({ isMobile: true });

    await longPress(screen.getByText("alpha-thread"));
    expect(container.querySelector('[data-thread-menu=""]')).not.toBeNull();

    fireEvent.keyDown(document, { key: "Escape" });
    expect(container.querySelector('[data-thread-menu=""]')).toBeNull();
  });

  it("桌面端（未传 isMobile）长按不开任何菜单", async () => {
    vi.useFakeTimers();
    const { container } = renderSidebar();

    await longPress(screen.getByText("alpha-thread"));

    expect(container.querySelector('[data-thread-menu=""]')).toBeNull();
    expect(container.querySelector('[role="menu"]')).toBeNull();
  });
});

describe("ThreadSidebar 搜索", () => {
  const searchBox = () => openSearchBox();

  it("手机端：搜索框与会话行同属滚动容器（随列表滚动）", () => {
    const { container } = renderSidebar({ isMobile: true });
    const row = container.querySelector("[data-group-row]")!;
    const scroller = row.closest(".overflow-y-auto");
    expect(scroller).not.toBeNull();
    expect(searchBox().closest(".overflow-y-auto")).toBe(scroller);
  });

  it("桌面端：搜索框在任何滚动容器之外（钉在列表上方）", () => {
    const { container } = renderSidebar();
    const row = container.querySelector("[data-group-row]")!;
    expect(row.closest(".overflow-y-auto")).not.toBeNull();
    expect(searchBox().closest(".overflow-y-auto")).toBeNull();
  });

  it("为滚动会话内容预留右侧滚动条安全间距", () => {
    const { container } = renderSidebar();
    const row = container.querySelector("[data-group-row]")!;
    const content = row.closest("[data-thread-list-content]");
    const scroller = row.closest(".overflow-y-auto");

    expect(content).not.toBeNull();
    expect(content!.className.split(/\s+/)).toContain("pr-4");
    expect(content!.parentElement).toBe(scroller);
  });

  it("搜索命中藏在「驱动会话」折叠小节里时，该小节搜索期间自动展开", () => {
    const withCard: WorkspaceGroup[] = [
      {
        workspace: "/proj",
        exists: true,
        threads: [
          { ...thread("t-card", "driven · card-1", "/proj"), driver_ref: "card-1", driver_project: "/proj" },
        ],
      },
    ];
    const { container } = renderSidebar({ groups: withCard });
    // 默认折叠：空闲时命中行不可见。
    expect(container.textContent).not.toContain("driven · card-1");
    fireEvent.change(searchBox(), { target: { value: "card-1" } });
    // 搜索期间小节自动展开：命中行可见。
    expect(container.textContent).toContain("driven · card-1");
    fireEvent.change(searchBox(), { target: { value: "" } });
    // 清空后恢复折叠。
    expect(container.textContent).not.toContain("driven · card-1");
  });

  it("搜索栏在 New thread 之后、会话列表之前", () => {
    const { container } = renderSidebar();
    const newThread = newThreadTrigger(container);
    const rows = container.querySelector('[data-group-row]')!;
    // 4 = DOCUMENT_POSITION_FOLLOWING
    expect(newThread.compareDocumentPosition(searchBox()) & 4).toBe(4);
    expect(searchBox().compareDocumentPosition(rows) & 4).toBe(4);
  });

  it("输入关键词后只留命中的会话与分组", () => {
    const { container } = renderSidebar();
    fireEvent.change(searchBox(), { target: { value: "beta" } });
    expect(container.textContent).toContain("beta-thread");
    expect(container.textContent).not.toContain("alpha-thread");
    // alpha 所在的 /work/projA 一行不剩 → 组头一并消失。
    expect(container.textContent).not.toContain("projA");
    expect(container.textContent).toContain("projB");
  });

  it("目录名命中时带出该目录全部会话", () => {
    const { container } = renderSidebar();
    fireEvent.change(searchBox(), { target: { value: "projA" } });
    expect(container.textContent).toContain("alpha-thread");
    expect(container.textContent).not.toContain("beta-thread");
  });

  it("无匹配时显示「无匹配会话」", () => {
    const { container } = renderSidebar();
    fireEvent.change(searchBox(), { target: { value: "zzz-nothing" } });
    expect(container.textContent).toContain("无匹配会话");
  });

  it("列表本身为空且正在搜索时，显示「无匹配会话」而不是「选择一个目录开始」", () => {
    // 这条锁住空态判据里的 `!searching` 那一半：没有它，一个空列表在搜索时
    // 会同时冒出「选择一个目录开始」，与「无匹配会话」互相打脸。
    const { container } = renderSidebar({ groups: [], pinned: [] });
    expect(container.textContent).toContain("选择一个目录开始");

    fireEvent.change(searchBox(), { target: { value: "anything" } });
    expect(container.textContent).toContain("无匹配会话");
    expect(container.textContent).not.toContain("选择一个目录开始");
  });

  it("折叠的分组在搜索期间自动展开，清空后恢复折叠", () => {
    const { container } = renderSidebar();
    // 先折叠 projA（第一个 Collapse 按钮属于它）。
    fireEvent.click(container.querySelector('[aria-label="Collapse"]')!);
    expect(container.textContent).not.toContain("alpha-thread");

    fireEvent.change(searchBox(), { target: { value: "alpha" } });
    expect(container.textContent).toContain("alpha-thread");

    fireEvent.change(searchBox(), { target: { value: "" } });
    expect(container.textContent).not.toContain("alpha-thread");
  });

  it("清除按钮仅在有内容时出现，点击后恢复完整列表", () => {
    const { container } = renderSidebar();
    expect(screen.queryByLabelText("清除搜索")).toBeNull();

    fireEvent.change(searchBox(), { target: { value: "beta" } });
    expect(screen.queryByLabelText("清除搜索")).not.toBeNull();
    expect(container.textContent).not.toContain("alpha-thread");

    fireEvent.click(screen.getByLabelText("清除搜索"));
    expect(searchBox().value).toBe("");
    expect(container.textContent).toContain("alpha-thread");
    expect(screen.queryByLabelText("清除搜索")).toBeNull();
  });

  it("Escape 清空查询", () => {
    const { container } = renderSidebar();
    fireEvent.change(searchBox(), { target: { value: "beta" } });
    fireEvent.keyDown(searchBox(), { key: "Escape" });
    expect(searchBox().value).toBe("");
    expect(container.textContent).toContain("alpha-thread");
  });

  it("搜索期间折叠控件被禁用，不会悄悄改掉清空后的折叠视图", () => {
    // 渲染在搜索期间忽略折叠态，折叠控件若仍可点，用户点了毫无反馈却写进了 Set，
    // 清空搜索后视图就被悄悄改掉——正是「清空即恢复」这条承诺的破口。
    const withCard: WorkspaceGroup[] = [
      {
        workspace: "/proj",
        exists: true,
        threads: [
          thread("t-plain", "plain-thread", "/proj"),
          { ...thread("t-card", "driven · card-1", "/proj"), driver_ref: "card-1", driver_project: "/proj" },
        ],
      },
    ];
    const { container } = renderSidebar({ groups: withCard });
    fireEvent.change(searchBox(), { target: { value: "proj" } });

    const collapse = container.querySelector<HTMLButtonElement>('[aria-label="Collapse"]')!;
    const boardToggle = container.querySelector<HTMLButtonElement>('[aria-label="看板会话"]')!;
    // 默认态：项目组展开（caret 是 Collapse），看板会话小节折叠（aria-expanded=false）。
    expect(collapse.disabled).toBe(true);
    expect(boardToggle.disabled).toBe(true);
    expect(boardToggle.getAttribute("aria-expanded")).toBe("true");
    fireEvent.click(collapse);
    fireEvent.click(boardToggle);

    // 清空后回到搜索前的折叠态：项目组仍展开、看板会话小节仍折叠。
    // 若上面两次点击写进了 Set，二者之一就会翻转，这里即失败。
    fireEvent.change(searchBox(), { target: { value: "" } });
    expect(container.querySelector('[aria-label="Collapse"]')).not.toBeNull();
    expect(container.querySelector('[aria-label="看板会话"]')!.getAttribute("aria-expanded")).toBe("false");
  });

  it("搜索期间置顶分区处于展开态", () => {
    const { container } = renderSidebar({ pinned: [pinnedThread("9", "pin-a")] });
    fireEvent.click(container.querySelector('[aria-label="Collapse pinned"]')!);
    expect(container.querySelectorAll("[data-pinned-row]")).toHaveLength(0);

    fireEvent.change(searchBox(), { target: { value: "pin-a" } });
    expect(container.querySelectorAll("[data-pinned-row]")).toHaveLength(1);
    expect(screen.getByLabelText("Collapse pinned").hasAttribute("disabled")).toBe(true);

    fireEvent.change(searchBox(), { target: { value: "" } });
    expect(container.querySelectorAll("[data-pinned-row]")).toHaveLength(0);
  });

  it("搜索期间双击会话行，[data-rename-input] 仍指向该行输入框", () => {
    const { container } = renderSidebar();
    fireEvent.change(searchBox(), { target: { value: "projA" } });
    fireEvent.doubleClick(screen.getByText("alpha-thread"));
    expect(container.querySelector("[data-rename-input]")).not.toBeNull();
    expect(container.querySelectorAll("[data-rename-input]")).toHaveLength(1);
  });

  it.each([
    { name: "桌面", isMobile: false },
    { name: "手机", isMobile: true },
  ])("$name 搜索框保留 search 语义及独立清除控件样式", ({ isMobile }) => {
    renderSidebar({ isMobile });
    const box = searchBox();
    expect(box.type).toBe("search");
    expect(box.classList.contains("thread-search-input")).toBe(true);
    expect(box.classList.contains("pr-8")).toBe(true);
  });

  it.each([
    { name: "桌面", isMobile: false },
    { name: "手机", isMobile: true },
  ])("$name 搜索框底色和边框对齐 New Thread 按钮", ({ isMobile }) => {
    renderSidebar({ isMobile });
    const newThreadButton = screen.getByRole("button", { name: /new thread|新建会话/i });
    const box = searchBox();

    for (const cls of ["border", "border-accent-soft-border", "bg-accent-soft"]) {
      expect(newThreadButton.classList.contains(cls)).toBe(true);
      expect(box.classList.contains(cls)).toBe(true);
    }
    expect(box.classList.contains("bg-surface")).toBe(false);
    expect(box.classList.contains("border-line")).toBe(false);
  });

  it.each([
    { name: "桌面", isMobile: false },
    { name: "手机", isMobile: true },
  ])("$name 清除按钮相对输入框垂直居中", ({ isMobile }) => {
    // `top-1/2` 的 50% 是相对**定位父级**算的。若父级仍是带 `pb-2` 的外层容器，
    // 它比输入框高 8px，按钮就会偏低 4px。这条钉住父级必须是输入框那一层。
    renderSidebar({ isMobile });
    fireEvent.change(searchBox(), { target: { value: "beta" } });
    const box = searchBox();
    const button = screen.getByRole("button", { name: "清除搜索" });
    const anchor = button.parentElement!;

    expect(anchor).toBe(box.parentElement);
    expect(anchor.classList.contains("relative")).toBe(true);
    expect(anchor.classList.contains("pb-2")).toBe(false);
    expect(button.classList.contains("top-1/2")).toBe(true);
    expect(button.classList.contains("-translate-y-1/2")).toBe(true);
  });

  it.each(["beta", "   "])("非空查询 %j 仅渲染一个自定义清除按钮", (value) => {
    renderSidebar();
    expect(screen.queryAllByRole("button", { name: "清除搜索" })).toHaveLength(0);
    fireEvent.change(searchBox(), { target: { value } });
    const buttons = screen.getAllByRole("button", { name: "清除搜索" });
    expect(buttons).toHaveLength(1);
    expect(buttons[0].getAttribute("type")).toBe("button");
    expect(buttons[0].getAttribute("title")).toBe("清除搜索");
    expect((buttons[0] as HTMLButtonElement).disabled).toBe(false);
    fireEvent.click(buttons[0]);
    expect(searchBox().value).toBe("");
    expect(screen.queryAllByRole("button", { name: "清除搜索" })).toHaveLength(0);
    expect(screen.queryByText("alpha-thread")).not.toBeNull();
  });

  it.each(["button", "escape"] as const)("%s 清空后保持搜索前的分组折叠状态", (via) => {
    const { container } = renderSidebar();
    fireEvent.click(container.querySelector('[aria-label="Collapse"]')!);
    expect(container.textContent).not.toContain("alpha-thread");
    fireEvent.change(searchBox(), { target: { value: "alpha" } });
    expect(container.textContent).toContain("alpha-thread");
    if (via === "button") {
      fireEvent.click(screen.getByRole("button", { name: "清除搜索" }));
    } else {
      fireEvent.keyDown(searchBox(), { key: "Escape" });
    }
    expect(searchBox().value).toBe("");
    expect(container.textContent).not.toContain("alpha-thread");
  });
});

describe("ThreadSidebar linked folders", () => {
  const linkedGroups: WorkspaceGroup[] = [
    { workspace: "/a", exists: true, threads: [thread("1", "one", "/a")] },
    { workspace: "/b", exists: true, threads: [thread("2", "two", "/b")] },
  ];
  const linkedWorkspaces: Workspace[] = [
    { path: "/a", exists: true, linked_to: null },
    { path: "/b", exists: true, linked_to: "/a" },
  ];

  it("nests a linked folder under its primary and hides it from the top level", () => {
    const { container } = renderSidebar({ groups: linkedGroups, workspaces: linkedWorkspaces });
    // 顶层组头只剩主根一个（附属根不再是顶层组）。
    expect(container.querySelectorAll("[data-ws-header]")).toHaveLength(1);
    // 附属根以嵌套小节出现，缩进显示。
    const child = container.querySelector<HTMLElement>('[data-linked-child="/b"]');
    expect(child).not.toBeNull();
    // 缩进发生在小节外层包裹元素上（小节头本身仍与组头同一起点基线）。
    expect(child!.parentElement!.className).toContain("pl-3");
    expect(screen.getByText("b")).toBeTruthy();
  });

  it("offers 关联文件夹 on the group menu and calls onLinkFolder", () => {
    const props = sidebarProps({ groups: linkedGroups, workspaces: linkedWorkspaces });
    const { container } = render(<ThreadSidebar {...props} />);
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-ws-header="/a"]')!);
    fireEvent.click(screen.getByText("关联文件夹…"));
    expect(props.onLinkFolder).toHaveBeenCalledWith("/a");
  });

  it("offers 取消关联 on a linked child and calls onUnlinkFolder", () => {
    const props = sidebarProps({ groups: linkedGroups, workspaces: linkedWorkspaces });
    const { container } = render(<ThreadSidebar {...props} />);
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-linked-child="/b"]')!);
    fireEvent.click(screen.getByText("取消关联"));
    expect(props.onUnlinkFolder).toHaveBeenCalledWith("/b");
  });

  it("does not offer New thread here for a linked child", () => {
    const { container } = renderSidebar({ groups: linkedGroups, workspaces: linkedWorkspaces });
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-linked-child="/b"]')!);
    expect(screen.queryByText("New thread here")).toBeNull();
  });

  // 搜索用数据：主根与附属根**同时**命中（两者路径都含 "proj"），主根因此留在
  // 结果里、附属根也就仍然嵌套（而不是被临时升到顶层）。
  const searchGroups: WorkspaceGroup[] = [
    { workspace: "/proj", exists: true, threads: [thread("1", "api", "/proj")] },
    { workspace: "/proj/docs", exists: true, threads: [thread("2", "guide", "/proj/docs")] },
  ];
  const searchWorkspaces: Workspace[] = [
    { path: "/proj", exists: true, linked_to: null },
    { path: "/proj/docs", exists: true, linked_to: "/proj" },
  ];

  it("shows a nested linked child's matching rows while searching", () => {
    // 搜索时命中行先被抽成扁平列表、再重新归拢到主根之下。若附属根小节在搜索期间
    // 不渲染（或被折叠状态挡住），用户搜到了却看不见——这条锁住"搜得到也看得见"。
    const { container } = renderSidebar({
      groups: searchGroups,
      workspaces: searchWorkspaces,
    });
    fireEvent.change(openSearchBox(), { target: { value: "proj" } });
    expect(container.querySelector('[data-linked-child="/proj/docs"]')).not.toBeNull();
    expect(container.textContent).toContain("guide");
  });

  it("hides New thread here for a linked child that search promoted to the top", () => {
    // 只命中附属根时它会临时落到顶层：菜单口径必须与嵌套时一致——附属根不能作
    // cwd。断言菜单真的开了，避免"元素不存在"造成的假通过。
    const { container } = renderSidebar({ groups: linkedGroups, workspaces: linkedWorkspaces });
    fireEvent.change(openSearchBox(), { target: { value: "two" } });
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-linked-child="/b"]')!);
    expect(screen.getByRole("menu").textContent).toContain("取消关联");
    expect(screen.queryByText("New thread here")).toBeNull();
  });

  it("keeps a linked child searchable by its own path after collapsing it", () => {
    // 折叠状态在搜索期间不应挡住命中行（与置顶分区/项目组同一口径）。
    const { container } = renderSidebar({
      groups: searchGroups,
      workspaces: searchWorkspaces,
    });
    fireEvent.click(
      container.querySelector<HTMLElement>('[data-linked-child="/proj/docs"]')!
        .querySelector('button[aria-label="Collapse"]')!,
    );
    expect(container.textContent).not.toContain("guide");
    fireEvent.change(openSearchBox(), { target: { value: "proj" } });
    expect(container.textContent).toContain("guide");
  });

  it("keeps an unlinked workspace as a top-level group with its full menu", () => {
    const { container } = renderSidebar();
    fireEvent.contextMenu(container.querySelectorAll<HTMLElement>("[data-ws-header]")[0]);
    expect(screen.getByText("New thread here")).toBeTruthy();
    expect(screen.getByText("关联文件夹…")).toBeTruthy();
  });
  it("indents a linked child's thread rows one level deeper than direct rows", () => {
    const { container } = renderSidebar({ groups: linkedGroups, workspaces: linkedWorkspaces });
    const rows = Array.from(container.querySelectorAll<HTMLElement>("[data-group-row]"));
    const direct = rows.find((r) => r.textContent!.includes("one"))!;
    const inChild = rows.find((r) => r.textContent!.includes("two"))!;
    expect(direct.className).toContain("pl-7");
    expect(inChild.className).toContain("pl-12");
  });

  it("collapses a linked child section from its own caret", () => {
    const { container } = renderSidebar({ groups: linkedGroups, workspaces: linkedWorkspaces });
    const child = container.querySelector<HTMLElement>('[data-linked-child="/b"]')!;
    fireEvent.click(child.querySelector('button[aria-label="Collapse"]')!);
    expect(container.textContent).not.toContain("two");
  });

  it("长按附属根小节头只给取消关联", async () => {
    vi.useFakeTimers();
    const props = sidebarProps({ groups: linkedGroups, workspaces: linkedWorkspaces, isMobile: true });
    const { container } = render(<ThreadSidebar {...props} />);

    const header = container.querySelector<HTMLElement>('[data-linked-child="/b"]')!;
    await longPress(header);

    const menu = container.querySelector('[role="menu"]');
    expect(menu!.textContent).toContain("取消关联");
    expect(menu!.textContent).not.toContain("New thread here");
    fireEvent.click(screen.getByText("取消关联"));
    expect(props.onUnlinkFolder).toHaveBeenCalledWith("/b");
  });
});

describe("ThreadSidebar per-project lead row", () => {
  /// 两个项目各自带一条 `role: "lead"` 与普通会话。旧实现只认全列表里最早的一条，
  /// 于是第二个项目的组长永远不显示——这正是本 reshape 要修的产品缺陷。
  const twoLeadGroups: WorkspaceGroup[] = [
    {
      workspace: "/work/projA",
      exists: true,
      threads: [
        { ...thread("a-1", "a-normal", "/work/projA"), updated_at: 30 },
        { ...thread("a-lead", "A 组长", "/work/projA"), role: "lead", created_at: 5 },
      ],
    },
    {
      workspace: "/work/projB",
      exists: true,
      threads: [
        { ...thread("b-1", "b-normal", "/work/projB"), updated_at: 20 },
        { ...thread("b-lead", "B 组长", "/work/projB"), role: "lead", created_at: 7 },
      ],
    },
  ];

  it("renders one lead row at top of each project group when leadAgentEnabled is true", () => {
    const { container } = renderSidebar({
      groups: twoLeadGroups,
      leadAgentEnabled: true,
    });
    const leadRows = Array.from(container.querySelectorAll<HTMLElement>("[data-lead-row]"));
    expect(leadRows.map((r) => r.getAttribute("data-thread-row"))).toEqual([
      "a-lead",
      "b-lead",
    ]);
    // 每个组长行都带头像。
    for (const row of leadRows) {
      expect(row.querySelector("[data-lead-avatar]")).not.toBeNull();
      // 组长是项目级固定入口：置顶/删除对它没有意义。
      expect(row.querySelector('button[aria-label="Pin thread"]')).toBeNull();
      expect(row.querySelector('button[aria-label="Delete thread"]')).toBeNull();
    }
    // 组内第一位就是组长（组头之后的第一条会话行）。
    const aGroup = container.querySelector<HTMLElement>('[data-ws-header="/work/projA"]')!
      .parentElement!;
    const firstRow = aGroup.querySelector<HTMLElement>("[data-thread-row]")!;
    expect(firstRow.getAttribute("data-thread-row")).toBe("a-lead");
  });

  it("renders the lead avatar as a picker button that does not select the thread", () => {
    const onSelect = vi.fn();
    const onSetLeadAvatar = vi.fn();
    const g: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [{ ...thread("lead", "组长", "/work/projA"), role: "lead" }],
      },
    ];
    const { container } = renderSidebar({
      groups: g,
      onSelect,
      onSetLeadAvatar,
      leadAgentEnabled: true,
    });
    // 默认头像：🧭。
    const trigger = screen.getByRole("button", { name: "更换组长头像" });
    expect(trigger.textContent).toContain("🧭");
    fireEvent.click(trigger);
    // 打开选择器，且没有把这次点击当成「选中会话」。
    expect(onSelect).not.toHaveBeenCalled();
    expect(container.querySelector("[data-lead-avatar-picker]")).not.toBeNull();

    // 选择 🦊 → 回调组长 thread_id 与新头像，并关闭浮层。
    fireEvent.click(screen.getByRole("button", { name: "🦊" }));
    expect(onSetLeadAvatar).toHaveBeenCalledWith("lead", "🦊");
    expect(container.querySelector("[data-lead-avatar-picker]")).toBeNull();
  });

  it("renders a custom avatar emoji on the lead row", () => {
    const g: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [{ ...thread("lead", "组长", "/work/projA"), role: "lead", avatar: "🐙" }],
      },
    ];
    renderSidebar({ groups: g, leadAgentEnabled: true, onSetLeadAvatar: vi.fn() });
    const trigger = screen.getByRole("button", { name: "更换组长头像" });
    expect(trigger.textContent).toContain("🐙");
  });

  it("does not show empty search message when only a lead matches search", () => {
    const { container } = renderSidebar({
      groups: twoLeadGroups,
      leadAgentEnabled: true,
    });
    fireEvent.change(openSearchBox(), { target: { value: "组长" } });
    expect(screen.queryByText("无匹配会话")).toBeNull();
    expect(container.querySelectorAll("[data-lead-row]").length).toBe(2);
  });

  it("defaults leadAgentEnabled to false so the lead renders as a normal row", () => {
    const { container } = renderSidebar({ groups: twoLeadGroups });
    expect(container.querySelector("[data-lead-row]")).toBeNull();
    // 数据不删：仍作为普通行可见。
    expect(container.querySelector('[data-thread-row="a-lead"]')).not.toBeNull();
  });
});

describe("会话分组框", () => {
  const boxThreads: ThreadSummary[] = [
    { ...thread("a", "A", "/work/projA"), updated_at: 30 },
    { ...thread("b", "B", "/work/projA"), updated_at: 20 },
    { ...thread("c", "C", "/work/projA"), updated_at: 10 },
  ];
  const boxGroups: WorkspaceGroup[] = [
    {
      workspace: "/work/projA",
      exists: true,
      threads: boxThreads,
      groups: [{ id: "grp-1", name: "登录模块", description: "三条线", threadIds: ["b", "c"] }],
    },
  ];

  it("组名常显，描述只在展开时出现，成员不再单列", () => {
    const { container, getByText, queryByText } = renderSidebar({ groups: boxGroups });
    expect(getByText("登录模块")).toBeTruthy();
    expect(queryByText("三条线")).toBeNull();
    // 折叠态下成员不渲染（与目录折叠同一口径）。
    expect(container.querySelectorAll('[data-thread-row="b"]').length).toBe(0);
    expect(container.querySelectorAll("[data-group-box]").length).toBe(1);
  });

  it("展开后显示描述与成员，折叠后成员收起", () => {
    const { container, getByLabelText, getByText, queryByText } = renderSidebar({
      groups: boxGroups,
    });
    fireEvent.click(getByLabelText("展开分组 登录模块"));
    expect(getByText("三条线")).toBeTruthy();
    expect(container.querySelectorAll('[data-thread-row="b"]').length).toBe(1);
    expect(container.querySelectorAll('[data-thread-row="c"]').length).toBe(1);
    fireEvent.click(getByLabelText("折叠分组 登录模块"));
    expect(queryByText("三条线")).toBeNull();
  });

  it("归组会话在目录里只出现一次（不再单列），未归组的仍单列", () => {
    const { container, getByLabelText } = renderSidebar({ groups: boxGroups });
    fireEvent.click(getByLabelText("展开分组 登录模块"));
    expect(container.querySelectorAll('[data-thread-row="a"]').length).toBe(1);
    expect(container.querySelectorAll('[data-thread-row="b"]').length).toBe(1);
    expect(container.querySelectorAll('[data-thread-row="c"]').length).toBe(1);
  });

  it("主项目分组框左外边距与直属会话行对齐，框内成员使用框内相对缩进", () => {
    const { container, getByLabelText } = renderSidebar({ groups: boxGroups });
    const box = container.querySelector<HTMLElement>('[data-group-box="grp-1"]')!;
    const directRow = container.querySelector<HTMLElement>('[data-thread-row="a"]')!;
    expect(directRow.className).toContain("pl-7");
    expect(box.className).toContain("ml-7");
    expect(box.className).toContain("mr-2");
    expect(box.className).not.toContain("mx-2");

    fireEvent.click(getByLabelText("展开分组 登录模块"));
    const memberRow = container.querySelector<HTMLElement>('[data-thread-row="b"]')!;
    expect(memberRow.className).toContain("pl-5");
    expect(memberRow.className).not.toContain("pl-10");
    expect(memberRow.className).not.toContain("pl-12");
  });

  it("附属目录分组框左外边距与附属目录会话行对齐，框内成员不重复叠加缩进", () => {
    const linkedGroups: WorkspaceGroup[] = [
      {
        workspace: "/work/parent",
        exists: true,
        threads: [thread("p1", "P1", "/work/parent")],
      },
      {
        workspace: "/work/child",
        exists: true,
        threads: [
          { ...thread("c1", "C1", "/work/child"), updated_at: 30 },
          { ...thread("c2", "C2", "/work/child"), updated_at: 20 },
          { ...thread("c3", "C3", "/work/child"), updated_at: 10 },
        ],
        groups: [{ id: "grp-child", name: "子目录组", description: "", threadIds: ["c2", "c3"] }],
      },
    ];
    const linkedWorkspaces: Workspace[] = [
      { path: "/work/parent", exists: true },
      { path: "/work/child", exists: true, linked_to: "/work/parent" },
    ];
    const { container, getByLabelText } = renderSidebar({
      groups: linkedGroups,
      workspaces: linkedWorkspaces,
    });
    const childDirect = container.querySelector<HTMLElement>('[data-thread-row="c1"]')!;
    const childBox = container.querySelector<HTMLElement>('[data-group-box="grp-child"]')!;
    expect(childDirect.className).toContain("pl-12");
    expect(childBox.className).toContain("ml-12");
    expect(childBox.className).toContain("mr-2");
    expect(childBox.className).not.toContain("mx-2");

    fireEvent.click(getByLabelText("展开分组 子目录组"));
    const memberRow = container.querySelector<HTMLElement>('[data-thread-row="c2"]')!;
    expect(memberRow.className).toContain("pl-5");
    expect(memberRow.className).not.toContain("pl-12");
  });

  it("多选两个会话后点「新建组」并回车，发出正确的 RPC 参数", async () => {
    const onCreateGroup = vi.fn().mockResolvedValue(true);
    renderSidebar({ groups: [{ workspace: "/work/projA", exists: true, threads: boxThreads }], onCreateGroup });
    fireEvent.click(screen.getByText("A"), { ctrlKey: true });
    fireEvent.click(screen.getByText("B"), { ctrlKey: true });
    fireEvent.click(screen.getByText("新建组（2）"));
    const input = document.querySelector<HTMLInputElement>("[data-new-group-name]")!;
    fireEvent.change(input, { target: { value: "登录模块" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(onCreateGroup).toHaveBeenCalledWith("/work/projA", "登录模块", "", ["a", "b"]),
    );
  });

  it("Cmd 连点三条会话后，按钮显示 3 且三条都进组", async () => {
    // 现场回归：用户按住 Cmd 依次点三条，按钮却显示「新建组（2）」。
    // 三次真实点击的 `detail` 依次是 1、2、3（浏览器按连击计数，修饰键不参与
    // 判定），所以必须按真实序列驱动，而不是清一色 detail=1。
    const onCreateGroup = vi.fn().mockResolvedValue("g-new");
    renderSidebar({
      groups: [{ workspace: "/work/projA", exists: true, threads: boxThreads }],
      onCreateGroup,
    });
    fireEvent.click(screen.getByText("A"), { metaKey: true, detail: 1 });
    fireEvent.click(screen.getByText("B"), { metaKey: true, detail: 2 });
    fireEvent.click(screen.getByText("C"), { metaKey: true, detail: 3 });

    expect(screen.getByText("新建组（3）")).toBeTruthy();

    fireEvent.click(screen.getByText("新建组（3）"));
    const input = document.querySelector<HTMLInputElement>("[data-new-group-name]")!;
    fireEvent.change(input, { target: { value: "登录模块" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(onCreateGroup).toHaveBeenCalled());
    expect(onCreateGroup.mock.calls[0][3]).toEqual(["a", "b", "c"]);
  });

  it("Cmd 选中三条会话时，组长行也算一条（不再被点成跳转）", async () => {
    // 现场回归：三条里有一条是组长行时，按钮只显示「新建组（2）」。
    // 组长行的 onClick 没接修饰键分支，Cmd+点击直接走 onSelect——那一行既没进
    // 选择集，还把用户的注意力跳走了。
    const lead = { ...thread("lead", "组长", "/work/projA"), role: "lead" };
    const g: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [lead, thread("b", "B", "/work/projA"), thread("c", "C", "/work/projA")],
      },
    ];
    const onSelect = vi.fn();
    const { container } = renderSidebar({ groups: g, onSelect, leadAgentEnabled: true });
    fireEvent.click(container.querySelector("[data-lead-row]")!, { metaKey: true, detail: 1 });
    fireEvent.click(screen.getByText("B"), { metaKey: true, detail: 2 });
    fireEvent.click(screen.getByText("C"), { metaKey: true, detail: 3 });

    expect(onSelect).not.toHaveBeenCalled();
    expect(screen.getByText("新建组（3）")).toBeTruthy();
  });

  it("无修饰键时普通会话行整行可拖", () => {
    const grouped: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [thread("a", "A", "/work/projA"), thread("b", "B", "/work/projA")],
        groups: [{ id: "g1", name: "登录模块", description: "", threadIds: ["a"] }],
      },
    ];
    const { container } = renderSidebar({ groups: grouped });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    const row = container.querySelector<HTMLElement>('[data-thread-row="a"]')!;
    // 按下并越过阈值后进入拖拽态：悬停到框外的会话行上会亮出落点。
    fireEvent.pointerDown(row, { clientX: 10, clientY: 10, button: 0, pointerId: 1 });
    fireEvent.pointerMove(window, { clientX: 24, clientY: 10, pointerId: 1 });
    fireEvent.pointerEnter(container.querySelector('[data-thread-row="b"]')!, { pointerId: 1 });
    expect(container.querySelector("[data-group-drop-target]")).not.toBeNull();
    fireEvent.pointerUp(window, { pointerId: 1 });
    // 手柄已经删掉：整行可拖之后它是多余的第二入口。
    expect(container.querySelector("[data-drag-handle]")).toBeNull();
  });

  it("按着 Cmd 时按下不起手拖拽（点击多选不能被抢走）", () => {
    // 多选靠点击攒起来。按着修饰键时行不该成为拖拽源，否则「按下 + 轻微移动」
    // 会被当成拖拽起点，click 就没了——「点了三条只记到两条」正是这条路。
    const g: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [thread("a", "A", "/work/projA"), thread("b", "B", "/work/projA")],
        groups: [{ id: "g1", name: "登录模块", description: "", threadIds: ["a"] }],
      },
    ];
    const { container } = renderSidebar({ groups: g });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    const row = container.querySelector<HTMLElement>('[data-thread-row="a"]')!;
    const other = container.querySelector<HTMLElement>('[data-thread-row="b"]')!;

    fireEvent.keyDown(document, { key: "Meta" });
    fireEvent.pointerDown(row, { clientX: 10, clientY: 10, button: 0, pointerId: 1 });
    fireEvent.pointerMove(window, { clientX: 40, clientY: 10, pointerId: 1 });
    fireEvent.pointerEnter(other, { pointerId: 1 });
    expect(container.querySelector("[data-group-drop-target]")).toBeNull();
    fireEvent.pointerUp(window, { pointerId: 1 });

    // 松开修饰键后同一手势就能拖了。
    fireEvent.keyUp(document, { key: "Meta" });
    fireEvent.pointerDown(row, { clientX: 10, clientY: 10, button: 0, pointerId: 1 });
    fireEvent.pointerMove(window, { clientX: 40, clientY: 10, pointerId: 1 });
    fireEvent.pointerEnter(other, { pointerId: 1 });
    expect(container.querySelector("[data-group-drop-target]")).not.toBeNull();
    fireEvent.pointerUp(window, { pointerId: 1 });
  });

  it("按着 Cmd 时点击三条仍然只选三条、不触发拖拽", () => {
    const onSelect = vi.fn();
    const g: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [
          thread("a", "A", "/work/projA"),
          thread("b", "B", "/work/projA"),
          thread("c", "C", "/work/projA"),
        ],
      },
    ];
    const { container } = renderSidebar({ groups: g, onSelect });
    fireEvent.keyDown(document, { key: "Meta" });
    fireEvent.click(screen.getByText("A"), { metaKey: true, detail: 1 });
    fireEvent.click(screen.getByText("B"), { metaKey: true, detail: 2 });
    fireEvent.click(screen.getByText("C"), { metaKey: true, detail: 3 });
    expect(container.querySelector("[data-selection-bar]")?.textContent).toContain("新建组（3）");
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("先打开一条会话，再 Cmd 点另外两条，三條都算进选择集", async () => {
    // 现场回归：会话 A 在前台（currentId），按住 Cmd 点 B、C，按钮却只显示
    // 「新建组（2）」——A 虽是用户眼里的「当前这条」，却从没进过选择集。
    // 期望是「前面那条 + Cmd 点到的两条」= 3。
    const onCreateGroup = vi.fn().mockResolvedValue("g-new");
    const g: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [
          thread("a", "A", "/work/projA"),
          thread("b", "B", "/work/projA"),
          thread("c", "C", "/work/projA"),
        ],
      },
    ];
    renderSidebar({ groups: g, currentId: "a", onCreateGroup });

    fireEvent.click(screen.getByText("B"), { metaKey: true, detail: 1 });
    fireEvent.click(screen.getByText("C"), { metaKey: true, detail: 2 });

    expect(screen.getByText("新建组（3）")).toBeTruthy();

    fireEvent.click(screen.getByText("新建组（3）"));
    const input = document.querySelector<HTMLInputElement>("[data-new-group-name]")!;
    fireEvent.change(input, { target: { value: "登录模块" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(onCreateGroup).toHaveBeenCalled());
    expect(onCreateGroup.mock.calls[0][3]).toEqual(["a", "b", "c"]);
  });

  it("前台会话自己也带上选中样式", async () => {
    const g: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [thread("a", "A", "/work/projA"), thread("b", "B", "/work/projA")],
      },
    ];
    const { container } = renderSidebar({ groups: g, currentId: "a" });
    fireEvent.click(screen.getByText("B"), { metaKey: true, detail: 1 });
    // 前台会话必须显得"被选中"，否则用户无从知道它会进组。
    // 青蓝刷新后激活行改用淡青蓝实底 + 青蓝文字，不再挂灰色内描边。
    const activeRowCls = container.querySelector('[data-thread-row="a"]')!.className;
    expect(activeRowCls).toContain("bg-accent-tint");
    expect(activeRowCls).toContain("text-accent-fg");
  });

  it("再点一次前台会话自身把它移出选择集", async () => {
    const g: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [thread("a", "A", "/work/projA"), thread("b", "B", "/work/projA")],
      },
    ];
    renderSidebar({ groups: g, currentId: "a" });
    fireEvent.click(screen.getByText("B"), { metaKey: true, detail: 1 });
    expect(screen.getByText("新建组（2）")).toBeTruthy();
    fireEvent.click(screen.getByText("A"), { metaKey: true, detail: 2 });
    expect(screen.getByText("新建组（1）")).toBeTruthy();
  });

  it("点击组名就地编辑，Enter 保存", async () => {
    const onUpdateGroup = vi.fn().mockResolvedValue(true);
    renderSidebar({ groups: boxGroups, onUpdateGroup });
    fireEvent.click(screen.getByText("登录模块"));
    const input = document.querySelector<HTMLInputElement>("[data-group-name-input]")!;
    fireEvent.change(input, { target: { value: "扫码登录" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(onUpdateGroup).toHaveBeenCalledWith("/work/projA", "grp-1", { name: "扫码登录" }),
    );
  });

  it("展开后点描述就地编辑，失焦保存", async () => {
    const onUpdateGroup = vi.fn().mockResolvedValue(true);
    renderSidebar({ groups: boxGroups, onUpdateGroup });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.click(screen.getByText("三条线"));
    const area = document.querySelector<HTMLTextAreaElement>("[data-group-description-input]")!;
    fireEvent.change(area, { target: { value: "两条线" } });
    fireEvent.blur(area);
    await waitFor(() =>
      expect(onUpdateGroup).toHaveBeenCalledWith("/work/projA", "grp-1", { description: "两条线" }),
    );
  });

  it("点描述进入编辑后，点击其它会话行即保存", async () => {
    // 用户要的正是这个：点别处 = 保存。浏览器在点击他处时会先把焦点移走并触发
    // blur，所以这条链本该自然成立——但会话行的 `pointerdown` 为了挡住 WebKit
    // 的原生文本拖拽而调了 `preventDefault`，那恰好抑制了焦点转移，blur 不再来，
    // 描述就一直停在编辑态。故这条用**会话行按下**（真正坏掉的那条路）来钉。
    const onUpdateGroup = vi.fn().mockResolvedValue(true);
    const { container } = renderSidebar({ groups: boxGroups, onUpdateGroup });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.click(screen.getByText("三条线"));
    const area = container.querySelector<HTMLTextAreaElement>("[data-group-description-input]")!;
    fireEvent.change(area, { target: { value: "两条线" } });
    fireEvent.pointerDown(container.querySelector<HTMLElement>('[data-thread-row="b"]')!);
    await waitFor(() =>
      expect(onUpdateGroup).toHaveBeenCalledWith("/work/projA", "grp-1", { description: "两条线" }),
    );
  });

  it("点组名进入编辑后，点击其它区域也保存", async () => {
    // 同一条路：组名输入框一样会被「按下不转移焦点」卡住。
    const onUpdateGroup = vi.fn().mockResolvedValue(true);
    const two = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: boxThreads,
        groups: [
          { id: "grp-1", name: "登录模块", description: "", threadIds: ["b"] },
          { id: "grp-2", name: "支付模块", description: "", threadIds: ["c"] },
        ],
      },
    ] as WorkspaceGroup[];
    const { container } = renderSidebar({ groups: two, onUpdateGroup });
    // 展开后才有成员行可点——而成员行正是那条会 preventDefault 的路径。
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.click(screen.getByText("登录模块"));
    const input = container.querySelector<HTMLInputElement>("[data-group-name-input]")!;
    fireEvent.change(input, { target: { value: "扫码登录" } });
    fireEvent.pointerDown(container.querySelector<HTMLElement>('[data-thread-row="b"]')!);
    await waitFor(() =>
      expect(onUpdateGroup).toHaveBeenCalledWith("/work/projA", "grp-1", { name: "扫码登录" }),
    );
  });

  it("组菜单里「删除组」调用 onDeleteGroup", async () => {
    const onDeleteGroup = vi.fn().mockResolvedValue(true);
    renderSidebar({ groups: boxGroups, onDeleteGroup });
    fireEvent.contextMenu(screen.getByText("登录模块"));
    fireEvent.click(screen.getByText("删除组"));
    await waitFor(() => expect(onDeleteGroup).toHaveBeenCalledWith("/work/projA", "grp-1"));
  });

  it("会话菜单能在组件之间加组，也能移出当前组", async () => {
    const onSetGroupMembers = vi.fn().mockResolvedValue(true);
    const withTwo: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: boxThreads,
        groups: [
          { id: "grp-1", name: "登录模块", description: "", threadIds: ["b"] },
          { id: "grp-2", name: "本周重点", description: "", threadIds: [] },
        ],
      },
    ];
    renderSidebar({ groups: withTwo, onSetGroupMembers });

    // 把未归组的 a 加进「本周重点」。
    fireEvent.contextMenu(screen.getByText("A"));
    fireEvent.click(screen.getByText("加入 本周重点"));
    await waitFor(() =>
      expect(onSetGroupMembers).toHaveBeenCalledWith("/work/projA", "grp-2", ["a"]),
    );

    // b 已在「登录模块」，菜单给出的是"移出"，且移出后成员里不再有它。
    // 组成员在框折叠时不渲染，先展开。
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.contextMenu(screen.getByText("B"));
    fireEvent.click(screen.getByText("移出分组（登录模块）"));
    await waitFor(() =>
      expect(onSetGroupMembers).toHaveBeenLastCalledWith("/work/projA", "grp-1", []),
    );
  });

  it("搜索时组框自动展开并只留命中成员", () => {
    const { container, queryByText } = renderSidebar({ groups: boxGroups });
    // 折叠态下 b/c 都不渲染。
    expect(container.querySelectorAll('[data-thread-row="b"]').length).toBe(0);

    fireEvent.change(openSearchBox(), { target: { value: "C" } });
    // 命中 c 的框自动展开：c 出现，未命中的 b 不出现。
    expect(container.querySelectorAll('[data-thread-row="c"]').length).toBe(1);
    expect(container.querySelectorAll('[data-thread-row="b"]').length).toBe(0);
    // 框本身（组名）仍在，用户知道 c 属于哪个组。
    expect(queryByText("登录模块")).toBeTruthy();
  });

  it("搜索组名时整框保留并展开", () => {
    const { container } = renderSidebar({ groups: boxGroups });
    fireEvent.change(openSearchBox(), { target: { value: "登录模块" } });
    expect(container.querySelectorAll('[data-thread-row="b"]').length).toBe(1);
    expect(container.querySelectorAll('[data-thread-row="c"]').length).toBe(1);
  });

  it("置顶的组内会话仍留在框里（spec 刻意例外）", () => {
    const pinnedInBox: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [{ ...thread("b", "B", "/work/projA"), pinned: true }],
        groups: [{ id: "grp-1", name: "登录模块", description: "", threadIds: ["b"] }],
      },
    ];
    const { container, getByLabelText } = renderSidebar({
      groups: pinnedInBox,
      pinned: [{ ...thread("b", "B", "/work/projA"), pinned: true }],
    });
    fireEvent.click(getByLabelText("展开分组 登录模块"));
    // 顶部置顶区 1 条 + 框内 1 条。
    expect(container.querySelectorAll('[data-thread-row="b"]').length).toBe(2);
    expect(container.querySelectorAll('[data-pinned-row]').length).toBe(1);
  });
});

describe("多选操作条的视觉一致性", () => {
  // 侧栏的块级控件（「+ New thread」、搜索框）统一 `rounded-md`（6px）。
  // 新建组按钮是同一列的整宽按钮，用 `rounded`（4px）会显得比上下文更"锐"，
  // 与相邻控件对不齐。这条静态门禁把「同一套圆角」钉住。
  const selectionButton = (overrides: Partial<ComponentProps<typeof ThreadSidebar>> = {}) => {
    const threads: ThreadSummary[] = [
      thread("a", "A", "/work/projA"),
      thread("b", "B", "/work/projA"),
    ];
    renderSidebar({ groups: [{ workspace: "/work/projA", exists: true, threads }], ...overrides });
    fireEvent.click(screen.getByText("A"), { ctrlKey: true });
    fireEvent.click(screen.getByText("B"), { ctrlKey: true });
    return document.querySelector<HTMLButtonElement>("[data-selection-bar] button")!;
  };

  it("新建组按钮与侧栏其它块级控件同圆角（rounded-md）", () => {
    const btn = selectionButton();
    expect(btn.textContent).toContain("新建组（2）");
    expect(btn.className).toContain("rounded-md");
    // 不带裸 `rounded`（4px）——它会被 Tailwind 按类名顺序覆盖成更小的圆角。
    expect(btn.className.split(/\s+/)).not.toContain("rounded");
  });

  it("输入态的两个输入框也是 rounded-md", () => {
    selectionButton();
    fireEvent.click(document.querySelector<HTMLButtonElement>("[data-selection-bar] button")!);
    for (const sel of ["[data-new-group-name]", "[data-new-group-description]"]) {
      const el = document.querySelector<HTMLInputElement>(sel)!;
      expect(el.className).toContain("rounded-md");
      expect(el.className.split(/\s+/)).not.toContain("rounded");
    }
  });
});

describe("多选：连击不能吞掉第二次 Cmd 点击", () => {
  // macOS 上在同一行附近连点两次，第二次 click 的 `detail` 是 2（浏览器按连击
  // 计数）。原先的双击保护写在修饰键分支**之前**，于是 Cmd+点 A、Cmd+点 B 时
  // 第二次点击被当成双击返回，选择集只剩 A——用户看到「选了两条，只进去一条」。
  const twoThreads: WorkspaceGroup[] = [
    {
      workspace: "/work/projA",
      exists: true,
      threads: [thread("a", "A", "/work/projA"), thread("b", "B", "/work/projA")],
    },
  ];

  it("第二次 Cmd 点击带 detail=2 时仍然加选", () => {
    renderSidebar({ groups: twoThreads });
    fireEvent.click(screen.getByText("A"), { metaKey: true, detail: 1 });
    fireEvent.click(screen.getByText("B"), { metaKey: true, detail: 2 });
    expect(document.querySelector("[data-selection-bar]")?.textContent).toContain("新建组（2）");
  });

  it("无修饰键的双击仍然只打开一次会话", () => {
    const onSelect = vi.fn();
    renderSidebar({ groups: twoThreads, onSelect });
    fireEvent.click(screen.getByText("A"), { detail: 1 });
    fireEvent.click(screen.getByText("A"), { detail: 2 });
    expect(onSelect).toHaveBeenCalledTimes(1);
  });

  it("Shift 连选也不被 detail 拦截", () => {
    renderSidebar({ groups: twoThreads });
    fireEvent.click(screen.getByText("A"), { metaKey: true, detail: 1 });
    fireEvent.click(screen.getByText("B"), { shiftKey: true, detail: 2 });
    expect(document.querySelector("[data-selection-bar]")?.textContent).toContain("新建组（2）");
  });
});

describe("组框：加入会话只走拖拽", () => {
  const base: WorkspaceGroup[] = [
    {
      workspace: "/work/projA",
      exists: true,
      threads: [
        thread("a", "A", "/work/projA"),
        thread("b", "B", "/work/projA"),
        thread("c", "C", "/work/projA"),
      ],
      groups: [{ id: "g1", name: "登录模块", description: "", threadIds: ["a", "b"] }],
    },
  ];

  it("组框头不再有「+」按钮与候选列表", () => {
    // 「+」把「把会话放进组」表达成一次菜单选择，实测不直观；拖拽才是用户
    // 脑子里的那个动作。同一件事只留一个入口。
    const { container } = renderSidebar({ groups: base });
    expect(container.querySelector("[data-group-add]")).toBeNull();
    expect(container.querySelector("[data-group-add-picker]")).toBeNull();
    expect(container.querySelector("[data-add-candidate]")).toBeNull();
  });

  it("组框头显示成员数", () => {
    renderSidebar({ groups: base });
    expect(document.querySelector("[data-group-count]")?.textContent).toBe("2");
  });

  it("新建组成功后自动展开新框", async () => {
    // 服务端返回新组 id，前端据此展开；否则框停在折叠态，看不出成员进去了。
    const onCreateGroup = vi.fn().mockResolvedValue("g-new");
    const { container, rerender } = renderSidebar({
      groups: [{ workspace: "/work/projA", exists: true, threads: base[0].threads }],
      onCreateGroup,
    });
    fireEvent.click(screen.getByText("A"), { metaKey: true, detail: 1 });
    fireEvent.click(screen.getByText("B"), { metaKey: true, detail: 2 });
    fireEvent.click(screen.getByText("新建组（2）"));
    const input = document.querySelector<HTMLInputElement>("[data-new-group-name]")!;
    fireEvent.change(input, { target: { value: "登录模块" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(onCreateGroup).toHaveBeenCalled());

    rerender(
      <ThreadSidebar
        {...sidebarProps({
          groups: [
            {
              workspace: "/work/projA",
              exists: true,
              threads: base[0].threads,
              groups: [{ id: "g-new", name: "登录模块", description: "", threadIds: ["a", "b"] }],
            },
          ],
          onCreateGroup,
        })}
      />,
    );
    // 展开后两条成员都渲染在框内（explicit：不是只靠总数，顺带确认折叠被打开）。
    expect(container.querySelector('[data-thread-row="a"]')).toBeTruthy();
    expect(container.querySelector('[data-thread-row="b"]')).toBeTruthy();
  });
});

describe("拖动会话进组", () => {
  const dragBase: WorkspaceGroup[] = [
    {
      workspace: "/work/projA",
      exists: true,
      threads: [
        thread("a", "A", "/work/projA"),
        thread("b", "B", "/work/projA"),
        thread("c", "C", "/work/projA"),
      ],
      groups: [{ id: "g1", name: "登录模块", description: "", threadIds: ["a"] }],
    },
  ];

  /**
   * 起手：按下并在同一行内移动一小段。
   *
   * 阈值是 4px——纯点击（含手抖一两像素）不该变成拖拽，那是「整行可拖会吞点击」
   * 的老问题的现代版：拖拽不该抢走点击。
   */
  const startDrag = (row: Element, x = 10, y = 10) => {
    fireEvent.pointerDown(row, { clientX: x, clientY: y, button: 0, pointerId: 1 });
    fireEvent.pointerMove(window, { clientX: x + 12, clientY: y, pointerId: 1 });
  };

  const hover = (el: Element) => fireEvent.pointerEnter(el, { pointerId: 1 });
  const release = () => fireEvent.pointerUp(window, { pointerId: 1 });

  it("当前会话行（正在查看的那条）同样能拖进组", async () => {
    // 用户报：被点中的当前会话拖不动，非当前会话进出组都正常。差别只在
    // `active` —— 这条钉住「当前会话行也是拖拽源」，否则它会成为唯一拖不动的行。
    const onSetGroupMembers = vi.fn().mockResolvedValue(true);
    const { container } = renderSidebar({ groups: dragBase, onSetGroupMembers, currentId: "c" });
    const row = container.querySelector<HTMLElement>('[data-thread-row="c"]')!;
    const box = container.querySelector<HTMLElement>('[data-group-box="g1"]')!;
    startDrag(row);
    hover(box);
    release();
    await waitFor(() =>
      expect(onSetGroupMembers).toHaveBeenCalledWith("/work/projA", "g1", ["a", "c"]),
    );
  });

  it("当前会话行也能被别的会话拖拽移出组", async () => {
    // 另一侧：当前会话行作为「移出」落点也必须有效。
    const onSetGroupMembers = vi.fn().mockResolvedValue(true);
    const { container } = renderSidebar({ groups: dragBase, onSetGroupMembers, currentId: "b" });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    const inGroup = container.querySelector<HTMLElement>('[data-thread-row="a"]')!;
    const currentRow = container.querySelector<HTMLElement>('[data-thread-row="b"]')!;
    startDrag(inGroup);
    hover(currentRow);
    release();
    await waitFor(() =>
      expect(onSetGroupMembers).toHaveBeenCalledWith("/work/projA", "g1", []),
    );
  });

  it("拖动一条未选中的行到组框只加这一条", async () => {
    const onSetGroupMembers = vi.fn().mockResolvedValue(true);
    const { container } = renderSidebar({ groups: dragBase, onSetGroupMembers });
    const row = container.querySelector<HTMLElement>('[data-thread-row="c"]')!;
    const box = container.querySelector<HTMLElement>('[data-group-box="g1"]')!;
    startDrag(row);
    hover(box);
    release();
    await waitFor(() =>
      expect(onSetGroupMembers).toHaveBeenCalledWith("/work/projA", "g1", ["a", "c"]),
    );
  });

  it("选中三条后拖其中一条进组，整批三条一起加，已在组内的跳过", async () => {
    const onSetGroupMembers = vi.fn().mockResolvedValue(true);
    const { container } = renderSidebar({ groups: dragBase, onSetGroupMembers });
    // `dragBase` 里 a 已在 g1 内，折叠态下该行不渲染，先展开。
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.click(screen.getByText("A"), { metaKey: true, detail: 1 });
    fireEvent.click(screen.getByText("B"), { metaKey: true, detail: 2 });
    fireEvent.click(screen.getByText("C"), { metaKey: true, detail: 3 });
    fireEvent.keyUp(document, { key: "Meta" });

    const row = container.querySelector<HTMLElement>('[data-thread-row="c"]')!;
    const box = container.querySelector<HTMLElement>('[data-group-box="g1"]')!;
    startDrag(row);
    hover(box);
    release();
    // a 已在组里 → 跳过；b、c 追加，顺序 = 组内既有 + 新追加。
    await waitFor(() =>
      expect(onSetGroupMembers).toHaveBeenCalledWith("/work/projA", "g1", ["a", "b", "c"]),
    );
  });

  it("三条都在组内时拖其中一条到框外会话行，三条一起移出", async () => {
    const onSetGroupMembers = vi.fn().mockResolvedValue(true);
    const three: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [
          thread("a", "A", "/work/projA"),
          thread("b", "B", "/work/projA"),
          thread("c", "C", "/work/projA"),
          thread("d", "D", "/work/projA"),
        ],
        groups: [{ id: "g1", name: "登录模块", description: "", threadIds: ["a", "b", "c"] }],
      },
    ];
    const { container } = renderSidebar({ groups: three, onSetGroupMembers });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.click(screen.getByText("A"), { metaKey: true, detail: 1 });
    fireEvent.click(screen.getByText("B"), { metaKey: true, detail: 2 });
    fireEvent.click(screen.getByText("C"), { metaKey: true, detail: 3 });
    fireEvent.keyUp(document, { key: "Meta" });

    const row = container.querySelector<HTMLElement>('[data-thread-row="a"]')!;
    const outside = container.querySelector<HTMLElement>('[data-thread-row="d"]')!;
    startDrag(row);
    hover(outside);
    release();
    await waitFor(() => expect(onSetGroupMembers).toHaveBeenCalledWith("/work/projA", "g1", []));
  });

  it("多选跨两个组时，从 A 组拖出只解散 A 组那批", async () => {
    const onSetGroupMembers = vi.fn().mockResolvedValue(true);
    const two: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [
          thread("a", "A", "/work/projA"),
          thread("b", "B", "/work/projA"),
          thread("c", "C", "/work/projA"),
          thread("d", "D", "/work/projA"),
          thread("e", "E", "/work/projA"),
        ],
        groups: [
          { id: "g1", name: "登录模块", description: "", threadIds: ["a", "b"] },
          { id: "g2", name: "支付模块", description: "", threadIds: ["c", "d"] },
        ],
      },
    ];
    const { container } = renderSidebar({ groups: two, onSetGroupMembers });
    // 两个组的成员都折在框里，先展开才能点到那两行。
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.click(screen.getByLabelText("展开分组 支付模块"));
    fireEvent.click(screen.getByText("A"), { metaKey: true, detail: 1 });
    fireEvent.click(screen.getByText("C"), { metaKey: true, detail: 2 });
    fireEvent.keyUp(document, { key: "Meta" });

    const row = container.querySelector<HTMLElement>('[data-thread-row="a"]')!;
    const outside = container.querySelector<HTMLElement>('[data-thread-row="e"]')!;
    startDrag(row);
    hover(outside);
    release();
    // 只有 g1 被写；g2 一动不动。
    await waitFor(() => expect(onSetGroupMembers).toHaveBeenCalledWith("/work/projA", "g1", ["b"]));
    expect(onSetGroupMembers).toHaveBeenCalledTimes(1);
  });

  it("拖到目录标题上不触发移出（目录标题不是落点）", async () => {
    const onSetGroupMembers = vi.fn().mockResolvedValue(true);
    const { container } = renderSidebar({ groups: dragBase, onSetGroupMembers });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    const row = container.querySelector<HTMLElement>('[data-thread-row="a"]')!;
    const header = container.querySelector<HTMLElement>('[data-ws-header="/work/projA"]')!;
    startDrag(row);
    hover(header);
    release();
    expect(onSetGroupMembers).not.toHaveBeenCalled();
  });

  it("拖到框外会话行上时该行高亮", () => {
    const { container } = renderSidebar({ groups: dragBase });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    const row = container.querySelector<HTMLElement>('[data-thread-row="a"]')!;
    const outside = container.querySelector<HTMLElement>('[data-thread-row="c"]')!;
    startDrag(row);
    hover(outside);
    expect(container.querySelector('[data-group-drop-target="c"]')).toBeTruthy();
  });

  it("松开后高亮熄灭", () => {
    const { container } = renderSidebar({ groups: dragBase });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    const row = container.querySelector<HTMLElement>('[data-thread-row="a"]')!;
    const outside = container.querySelector<HTMLElement>('[data-thread-row="c"]')!;
    startDrag(row);
    hover(outside);
    release();
    expect(container.querySelector("[data-group-drop-target]")).toBeNull();
  });

  it("拖到组框上时高亮该框", () => {
    const { container } = renderSidebar({ groups: dragBase });
    const row = container.querySelector<HTMLElement>('[data-thread-row="c"]')!;
    const box = container.querySelector<HTMLElement>('[data-group-box="g1"]')!;
    startDrag(row);
    hover(box);
    expect(container.querySelector("[data-group-drop-active]")).toBeTruthy();
  });

  it("按下会阻止原生文本拖拽（否则 WKWebView 会吞掉后续指针事件）", () => {
    // 真实 WKWebView 实测：在可选中文本上按下并拖动，WebKit 会启动原生
    // NSDragging 会话（伴随 `selectstart`），而 Tauri 装了原生拖放处理器，
    // 于是后续 pointermove/pointerup 一个都不再派发——拖拽永远走不到阈值。
    // jsdom 复现不了这条平台行为，所以这里钉住的是**我们必须做的那件事**：
    // 按下时 preventDefault，别让 WebKit 把这次手势认成文本选择。
    const { container } = renderSidebar({ groups: dragBase });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    const row = container.querySelector<HTMLElement>('[data-thread-row="a"]')!;
    const ev = createEvent.pointerDown(row, { bubbles: true, cancelable: true, button: 0, pointerId: 1 });
    fireEvent(row, ev);
    expect(ev.defaultPrevented).toBe(true);
  });

  it("手抖一两像素仍是点击：不进入拖拽态", () => {
    // 4px 阈值。这是「整行可拖会吞点击」那类问题的指针版：按下时的微小位移
    // 不该把一次点击变成拖拽。断言的是**拖拽没被激活**，而不是"没调用 RPC"
    // ——后者在没有落点时本来就恒真，钉不住阈值。
    const { container } = renderSidebar({ groups: dragBase });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    const row = container.querySelector<HTMLElement>('[data-thread-row="a"]')!;
    const outside = container.querySelector<HTMLElement>('[data-thread-row="c"]')!;
    fireEvent.pointerDown(row, { clientX: 10, clientY: 10, button: 0, pointerId: 1 });
    fireEvent.pointerMove(window, { clientX: 13, clientY: 10, pointerId: 1 });
    fireEvent.pointerEnter(outside, { pointerId: 1 });
    // 未越过阈值 → 落点不该亮。
    expect(container.querySelector("[data-group-drop-target]")).toBeNull();
    fireEvent.pointerUp(window, { pointerId: 1 });
  });

  it("越过阈值后才进入拖拽态", () => {
    const { container } = renderSidebar({ groups: dragBase });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    const row = container.querySelector<HTMLElement>('[data-thread-row="a"]')!;
    const outside = container.querySelector<HTMLElement>('[data-thread-row="c"]')!;
    fireEvent.pointerDown(row, { clientX: 10, clientY: 10, button: 0, pointerId: 1 });
    fireEvent.pointerMove(window, { clientX: 15, clientY: 10, pointerId: 1 });
    fireEvent.pointerEnter(outside, { pointerId: 1 });
    expect(container.querySelector("[data-group-drop-target]")).not.toBeNull();
    fireEvent.pointerUp(window, { pointerId: 1 });
  });

  it("置顶分区内的排序拖拽不受影响", () => {
    const onReorderPinned = vi.fn();
    const pinned = [pinnedThread("p1", "one"), pinnedThread("p2", "two")];
    const { container } = renderSidebar({ groups: dragBase, pinned, onReorderPinned });
    const rows = container.querySelectorAll<HTMLElement>("[data-pinned-row]");
    startDrag(rows[0]);
    hover(rows[1]);
    release();
    expect(onReorderPinned).toHaveBeenCalled();
  });
});

describe("分组功能（常开）", () => {
  const grouped: WorkspaceGroup[] = [
    {
      workspace: "/work/projA",
      exists: true,
      threads: [thread("a", "A", "/work/projA"), thread("b", "B", "/work/projA")],
      groups: [{ id: "g1", name: "登录模块", description: "三条线", threadIds: ["a", "b"] }],
    },
  ];

  // 2026-10-29 转正：`session_groups` 开关删除后，原先三个「开关关闭时…」的
  // 用例失去了被测对象（再没有"关闭"这个状态）。留下这条，钉住"分组是天生的
  // 默认行为"：组框在、成员收在框内不重复。
  it("分组框与成员收进框内，不需要任何开关", () => {
    const { container } = renderSidebar({ groups: grouped });
    expect(container.querySelector('[data-group-box="g1"]')).toBeTruthy();
    // 成员收在框里，不再重复出现在框外（框默认折叠，先展开）。
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    expect(container.querySelectorAll('[data-thread-row="a"]').length).toBe(1);
  });
});


describe("ThreadSidebar relative time", () => {
  /**
   * 用户报的「20xxxd」：`formatRelativeTime(0)` 曾被算成 1970 年 ⇒ 20758d。
   * 侧栏与离线提示条共用这个函数，故两处都必须钉住。
   */
  it("does not render a day count for a zero updated_at", () => {
    const { container } = renderSidebar({
      groups: [{ workspace: "/work/projA", exists: true, threads: [thread("1", "zero-time", "/work/projA")] }],
    });
    expect(container.textContent).not.toMatch(/\d{3,}d/);
  });

  it("still renders a normal age", () => {
    const { container } = renderSidebar({
      groups: [
        {
          workspace: "/work/projA",
          exists: true,
          threads: [{ ...thread("1", "fresh", "/work/projA"), updated_at: Date.now() - 5 * 24 * 3600_000 }],
        },
      ],
    });
    expect(container.textContent).toContain("5d");
  });

  /**
   * 排序键换成 `last_input_at` 之后，显示口径必须跟着换。
   *
   * 不换的话会出现「显示 1 分钟前的排在显示 5 分钟前的下面」——顺序与显示
   * 自相矛盾，用户会认为排序坏了。回退 `sidebarAge(t.updated_at)` 即红。
   */
  it("prefers last_input_at for the row age", () => {
    const now = Date.now();
    const { container } = renderSidebar({
      groups: [
        {
          workspace: "/work/projA",
          exists: true,
          threads: [
            {
              ...thread("1", "fresh", "/work/projA"),
              // 模型 5 分钟前才收尾，但用户 1 分钟前说过话 ⇒ 显示 1m。
              updated_at: now - 5 * 60_000,
              last_input_at: now - 60_000,
            },
          ],
        },
      ],
    });
    expect(container.textContent).toContain("1m");
    expect(container.textContent).not.toContain("5m");
  });

  it("falls back to updated_at when last_input_at is missing or zero", () => {
    const now = Date.now();
    const base = { ...thread("1", "legacy", "/work/projA"), updated_at: now - 5 * 60_000 };
    const { container } = renderSidebar({
      groups: [{ workspace: "/work/projA", exists: true, threads: [base] }],
    });
    expect(container.textContent).toContain("5m");
    cleanup();

    // 新服务端对旧 meta 发的是数值 0：`??` 不会回落，`||` 才会。
    const { container: zero } = renderSidebar({
      groups: [
        { workspace: "/work/projA", exists: true, threads: [{ ...base, last_input_at: 0 }] },
      ],
    });
    expect(zero.textContent).toContain("5m");
  });
});

describe("ThreadSidebar reveal（侧栏外部导航）", () => {
  const reveal = (threadId: string, nonce = 1) => ({ threadId, nonce });

  it("展开被收起目录并让目标行出现", () => {
    const { container, rerender } = renderSidebar({ currentId: null });
    // 先收起 projA（其下是 alpha-thread / id=1）。
    fireEvent.click(container.querySelector('[aria-label="Collapse"]')!);
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1") })} />);

    expect(container.querySelector('[data-thread-row="1"]')).not.toBeNull();
  });

  it("展开默认收起的「驱动会话」小节（该 Set 是反极性）", () => {
    const driverGroups: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [{ ...thread("d1", "driver-thread", "/work/projA"), driver_ref: "kanban" }],
      },
    ];
    const { container, rerender } = renderSidebar({ groups: driverGroups, currentId: null });
    // 默认收起：行不在 DOM 里。
    expect(container.querySelector('[data-thread-row="d1"]')).toBeNull();

    rerender(
      <ThreadSidebar
        {...sidebarProps({ groups: driverGroups, currentId: "d1", revealRequest: reveal("d1") })}
      />,
    );

    expect(container.querySelector('[data-thread-row="d1"]')).not.toBeNull();
  });

  it("展开折叠的组框让成员行出现", () => {
    const grouped: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [thread("1", "alpha-thread", "/work/projA")],
        groups: [{ id: "grp-1", name: "登录模块", description: "", threadIds: ["1"] }],
      },
    ];
    const { container, rerender } = renderSidebar({ groups: grouped, currentId: null });
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();

    rerender(
      <ThreadSidebar
        {...sidebarProps({ groups: grouped, currentId: "1", revealRequest: reveal("1") })}
      />,
    );

    expect(container.querySelector('[data-thread-row="1"]')).not.toBeNull();
  });

  it("置顶分区被收起时展开它", () => {
    const p = pinnedThread("9", "pinned-nine");
    const { container, rerender } = renderSidebar({ pinned: [p], currentId: null });
    fireEvent.click(container.querySelector('[aria-label="Collapse pinned"]')!);
    expect(container.querySelector('[data-pinned-row]')).toBeNull();

    rerender(
      <ThreadSidebar {...sidebarProps({ pinned: [p], currentId: "9", revealRequest: reveal("9") })} />,
    );

    expect(container.querySelector('[data-pinned-row]')).not.toBeNull();
  });

  it("清空搜索让被过滤掉的目标行重新出现", () => {
    const { container, rerender } = renderSidebar({ currentId: null });
    fireEvent.change(openSearchBox(), {
      target: { value: "no-such-thing" },
    });
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1") })} />);

    expect(container.querySelector('[data-thread-row="1"]')).not.toBeNull();
  });

  it("同一个 nonce 不重复展开（去重），新 nonce 才重跑", () => {
    const { container, rerender } = renderSidebar({ currentId: null });
    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1", 1) })} />);
    // 用户手动收起，同 nonce 不应把它重新展开。
    fireEvent.click(container.querySelector('[aria-label="Collapse"]')!);
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1", 1) })} />);
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1", 2) })} />);
    expect(container.querySelector('[data-thread-row="1"]')).not.toBeNull();
  });

  it("revealRequest 为 null 时不改变折叠状态", () => {
    const { container } = renderSidebar({ currentId: "1", revealRequest: null });
    fireEvent.click(container.querySelector('[aria-label="Collapse"]')!);
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();
  });

  it("多选态被清空，目标行不会被旧多选的 ring 盖过", () => {
    const { container, rerender } = renderSidebar({ currentId: "1" });
    // Cmd+点 beta-thread（id=2）进入多选：选择条出现。
    fireEvent.click(container.querySelector('[data-thread-row="2"]')!, { metaKey: true });
    expect(container.querySelector("[data-selection-bar]")).not.toBeNull();

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "2", revealRequest: reveal("2") })} />);

    expect(container.querySelector("[data-selection-bar]")).toBeNull();
  });

  it("行内重命名进行中收到 revealRequest 时退出重命名态", () => {
    const { container, rerender } = renderSidebar({ currentId: "1" });
    fireEvent.doubleClick(screen.getByText("alpha-thread"));
    expect(container.querySelector("[data-rename-input]")).not.toBeNull();

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "2", revealRequest: reveal("2") })} />);

    expect(container.querySelector("[data-rename-input]")).toBeNull();
  });

  it("组长行的 revealRequest 走常规组内展开路径，未知 threadId 静默跳过", () => {
    const leadGroups: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [
          { ...thread("lead-1", "lead-thread", "/work/projA"), role: "lead" },
          thread("1", "alpha-thread", "/work/projA"),
        ],
      },
    ];
    const { container, rerender } = renderSidebar({
      groups: leadGroups,
      currentId: null,
      leadAgentEnabled: true,
    });
    fireEvent.click(container.querySelector('[aria-label="Collapse"]')!);
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();
    expect(container.querySelector("[data-lead-row]")).toBeNull();

    // 组长已归位到组内第一行：揭示它必须展开它所在的项目组（旧实现里组长
    // 常显在列表顶部，有专门的早退分支；那条分支连同「全局唯一组长」一起删了）。
    rerender(
      <ThreadSidebar
        {...sidebarProps({
          groups: leadGroups,
          currentId: "lead-1",
          leadAgentEnabled: true,
          revealRequest: reveal("lead-1", 1),
        })}
      />,
    );
    expect(container.querySelector("[data-lead-row]")).not.toBeNull();
    expect(container.querySelector('[data-thread-row="1"]')).not.toBeNull();

    // 未知 threadId 静默跳过，同样不展开无关目录。
    fireEvent.click(container.querySelector('[aria-label="Collapse"]')!);
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();
    rerender(
      <ThreadSidebar
        {...sidebarProps({
          groups: leadGroups,
          currentId: "lead-1",
          leadAgentEnabled: true,
          revealRequest: reveal("missing-id", 2),
        })}
      />,
    );
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();
  });

  /** jsdom 的 rect 恒为 0；给滚动容器与目标行各打一份真矩形。 */
  function stubScrollGeometry(
    container: HTMLElement,
    row: HTMLElement,
    box: { top: number; height: number },
    rowTop: number,
    rowHeight = 32,
  ) {
    const scroller = container.querySelector<HTMLElement>(".overflow-y-auto")!;
    scroller.getBoundingClientRect = () =>
      ({
        top: box.top,
        bottom: box.top + box.height,
        height: box.height,
        left: 0,
        right: 200,
        width: 200,
        x: 0,
        y: box.top,
        toJSON: () => ({}),
      }) as DOMRect;
    row.getBoundingClientRect = () =>
      ({
        top: rowTop,
        bottom: rowTop + rowHeight,
        height: rowHeight,
        left: 0,
        right: 200,
        width: 200,
        x: 0,
        y: rowTop,
        toJSON: () => ({}),
      }) as DOMRect;
    return scroller;
  }

  it("目标行在视口下方时把侧栏滚下去", () => {
    const { container, rerender } = renderSidebar({ currentId: null });
    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1") })} />);

    const row = container.querySelector<HTMLElement>('[data-thread-row="1"]')!;
    const scroller = stubScrollGeometry(container, row, { top: 0, height: 400 }, 500);
    (scroller as HTMLElement).scrollTop = 100;

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1", 2) })} />);

    // 行底 532 超出容器底 400 → 向下滚 132。
    expect((container.querySelector(".overflow-y-auto") as HTMLElement).scrollTop).toBe(232);
  });

  it("目标行已完整可见时不改变滚动位置", () => {
    const { container, rerender } = renderSidebar({ currentId: null });
    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1") })} />);

    const row = container.querySelector<HTMLElement>('[data-thread-row="1"]')!;
    const scroller = stubScrollGeometry(container, row, { top: 0, height: 400 }, 100);
    scroller.scrollTop = 100;

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1", 2) })} />);

    expect((container.querySelector(".overflow-y-auto") as HTMLElement).scrollTop).toBe(100);
  });

  it("目录本来就没折叠时仍然会滚动（不依赖折叠态变化触发重渲染）", () => {
    // 不做任何折叠操作，直接 reveal：四个折叠态一个都没变。
    const { container, rerender } = renderSidebar({
      currentId: "1",
      revealRequest: reveal("1"),
    });
    const row = container.querySelector<HTMLElement>('[data-thread-row="1"]')!;
    // 容器顶 100、行顶 20：行在视口上方 80。初始 scrollTop 200。
    const scroller = stubScrollGeometry(container, row, { top: 100, height: 400 }, 20);
    scroller.scrollTop = 200;

    // 只换 nonce，折叠态依旧一个都不变。
    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1", 2) })} />);

    expect((container.querySelector(".overflow-y-auto") as HTMLElement).scrollTop).toBe(120);
  });

  it("行比容器还高时对齐顶部", () => {
    const { container, rerender } = renderSidebar({ currentId: null });
    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1") })} />);

    const row = container.querySelector<HTMLElement>('[data-thread-row="1"]')!;
    const scroller = stubScrollGeometry(container, row, { top: 0, height: 100 }, 300, 400);
    scroller.scrollTop = 0;

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1", 2) })} />);

    expect((container.querySelector(".overflow-y-auto") as HTMLElement).scrollTop).toBe(300);
  });

  it("当前会话行带 aria-current，其它行为 null", () => {
    const { container } = renderSidebar({ currentId: "1" });
    const active = container.querySelector('[data-thread-row="1"]')!;
    const other = container.querySelector('[data-thread-row="2"]')!;
    expect(active.getAttribute("aria-current")).toBe("true");
    expect(other.getAttribute("aria-current")).toBeNull();
  });

  it("组长行也带 aria-current", () => {
    const leadGroups: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [{ ...thread("L", "lead-thread", "/work/projA"), role: "lead" }],
      },
    ];
    const { container } = renderSidebar({
      groups: leadGroups,
      currentId: "L",
      leadAgentEnabled: true,
    });
    const leadRow = container.querySelector("[data-lead-row]")!;
    expect(leadRow.getAttribute("aria-current")).toBe("true");
  });

  it("置顶且在组框里的会话两行都带 aria-current", () => {
    const p = pinnedThread("b", "pinned-in-box");
    const grouped: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [p],
        groups: [{ id: "grp-b", name: "G", description: "", threadIds: ["b"] }],
      },
    ];
    const { container } = renderSidebar({ groups: grouped, pinned: [p], currentId: "b" });
    // 先展开组框才能看到框内那一行。
    fireEvent.click(container.querySelector('[aria-label="展开分组 G"]')!);
    const rows = container.querySelectorAll('[data-thread-row="b"]');
    expect(rows.length).toBe(2);
    for (const r of Array.from(rows)) expect(r.getAttribute("aria-current")).toBe("true");
  });

  it("renders the environment switcher above everything when provided", () => {
    const { container } = renderSidebar({
      environmentSwitcher: <button type="button">环境切换器占位</button>,
    });
    const aside = container.querySelector("aside")!;
    // 顶层第一个子节点就是切换器所在的容器：它必须回答「整个侧栏属于哪台机器」，
    // 所以不能排在「+ New thread」之后、更不能被列表滚走。
    const first = aside.firstElementChild as HTMLElement;
    expect(first.textContent).toContain("环境切换器占位");
    expect(aside.textContent!.indexOf("环境切换器占位")).toBeLessThan(
      aside.textContent!.indexOf("+ 新建会话"),
    );
  });

  it("renders no switcher container at all when the prop is absent", () => {
    const { container } = renderSidebar();
    const aside = container.querySelector("aside")!;
    // 顶层第一个子节点仍是「+ 新建会话」的包裹层：远端开关关着时侧栏结构不变。
    expect((aside.firstElementChild as HTMLElement).textContent).toContain("+ 新建会话");
  });
});

describe("多选右键菜单", () => {
  // 所有条目都未置顶：置顶行只渲染在 Pinned 区，不作为组内行出现，否则
  // `[data-thread-row]` 取不到、组内点击也点不到它。
  const mkGroups = (): WorkspaceGroup[] => [
    {
      workspace: "/work/projA",
      exists: true,
      threads: [
        { ...thread("a", "A", "/work/projA", "red"), pinned: false },
        { ...thread("b", "B", "/work/projA", "red"), pinned: false },
        { ...thread("c", "C", "/work/projA", "blue"), pinned: false },
      ],
      groups: [
        { id: "grp-1", name: "登录模块", description: "", threadIds: ["a"] },
        { id: "grp-2", name: "本周重点", description: "", threadIds: ["b"] },
      ],
    },
  ];

  it("多选后右键已选行弹出多选菜单（显示数量、隐藏重命名），右键未选行清空多选并弹单选菜单", () => {
    const { container } = renderSidebar({ groups: mkGroups() });
    // 展开两个组框以便点击 a / b
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.click(screen.getByLabelText("展开分组 本周重点"));

    fireEvent.click(screen.getByText("A"), { ctrlKey: true });
    fireEvent.click(screen.getByText("B"), { ctrlKey: true });
    expect(container.querySelector("[data-selection-bar]")).toBeTruthy();

    // 右键已选行 A：弹多选菜单
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-thread-row="a"]')!);
    const menu = container.querySelector<HTMLElement>("[data-thread-menu]")!;
    expect(menu).toBeTruthy();
    expect(menu.textContent).toContain("已选 2 个会话");
    expect(screen.queryByRole("menuitem", { name: "重命名" })).toBeNull();
    expect(screen.getByRole("menuitem", { name: "创建副本（2）" })).toBeTruthy();
    expect(screen.getByRole("menuitem", { name: "置顶（2）" })).toBeTruthy();
    expect(screen.getByRole("menuitem", { name: "删除（2）" })).toBeTruthy();
    // a 和 b 同为红色标签，红点高亮
    expect(screen.getByRole("menuitemradio", { name: "红" }).getAttribute("aria-checked")).toBe("true");

    // 右键未选行 C：清空多选，弹单会话菜单
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-thread-row="c"]')!);
    expect(container.querySelector("[data-selection-bar]")).toBeNull();
    expect(screen.getByRole("menuitem", { name: "重命名" })).toBeTruthy();
    expect(screen.getByRole("menuitem", { name: "删除" })).toBeTruthy();
  });

  it("多选右键支持批量打标签、置顶、创建副本、加入/移出分组，并在完成后清空多选", async () => {
    const onBatchSetTag = vi.fn();
    const onBatchTogglePin = vi.fn();
    const onBatchFork = vi.fn();
    const onSetGroupMembers = vi.fn().mockResolvedValue(true);

    const { container } = renderSidebar({
      groups: mkGroups(),
      onBatchSetTag,
      onBatchTogglePin,
      onBatchFork,
      onSetGroupMembers,
    });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.click(screen.getByLabelText("展开分组 本周重点"));

    const selectAB = () => {
      fireEvent.click(screen.getByText("A"), { ctrlKey: true });
      fireEvent.click(screen.getByText("B"), { ctrlKey: true });
      fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-thread-row="a"]')!);
    };

    // 1) 批量打标签
    selectAB();
    fireEvent.click(screen.getByRole("menuitemradio", { name: "绿" }));
    expect(onBatchSetTag).toHaveBeenCalledWith(["a", "b"], "green");
    expect(container.querySelector("[data-selection-bar]")).toBeNull();

    // 2) 两条都未置顶：置顶目标是全部 2 条
    selectAB();
    fireEvent.click(screen.getByRole("menuitem", { name: "置顶（2）" }));
    expect(onBatchTogglePin).toHaveBeenCalledWith(["a", "b"], true);
    expect(container.querySelector("[data-selection-bar]")).toBeNull();

    // 3) 批量创建副本
    selectAB();
    fireEvent.click(screen.getByRole("menuitem", { name: "创建副本（2）" }));
    expect(onBatchFork).toHaveBeenCalledWith(["a", "b"]);
    expect(container.querySelector("[data-selection-bar]")).toBeNull();

    // 4) 批量加入分组（b 尚未在 登录模块 中）
    selectAB();
    fireEvent.click(screen.getByRole("menuitem", { name: "加入 登录模块" }));
    await waitFor(() =>
      expect(onSetGroupMembers).toHaveBeenCalledWith("/work/projA", "grp-1", ["a", "b"]),
    );
    expect(container.querySelector("[data-selection-bar]")).toBeNull();

    // 5) 涉及多个组时显示「移出所在分组」并分别从各组摘除
    onSetGroupMembers.mockClear();
    selectAB();
    fireEvent.click(screen.getByRole("menuitem", { name: "移出所在分组" }));
    await waitFor(() => {
      expect(onSetGroupMembers).toHaveBeenCalledWith("/work/projA", "grp-1", []);
      expect(onSetGroupMembers).toHaveBeenCalledWith("/work/projA", "grp-2", []);
    });
    expect(container.querySelector("[data-selection-bar]")).toBeNull();
  });

  it("多选删除先弹确认框：取消时保留多选不删，确认后调用 onBatchDelete 并清空多选", () => {
    const confirmSpy = vi.spyOn(window, "confirm");
    const onBatchDelete = vi.fn();
    const { container } = renderSidebar({ groups: mkGroups(), onBatchDelete });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.click(screen.getByLabelText("展开分组 本周重点"));

    fireEvent.click(screen.getByText("A"), { ctrlKey: true });
    fireEvent.click(screen.getByText("B"), { ctrlKey: true });

    // 取消确认：不触发删除、保留多选
    confirmSpy.mockReturnValueOnce(false);
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-thread-row="a"]')!);
    fireEvent.click(screen.getByRole("menuitem", { name: "删除（2）" }));
    expect(confirmSpy).toHaveBeenCalledWith("确定删除选中的 2 个会话？");
    expect(onBatchDelete).not.toHaveBeenCalled();
    expect(container.querySelector("[data-selection-bar]")).toBeTruthy();

    // 同意确认：触发批量删除并清空多选
    confirmSpy.mockReturnValueOnce(true);
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-thread-row="a"]')!);
    fireEvent.click(screen.getByRole("menuitem", { name: "删除（2）" }));
    expect(onBatchDelete).toHaveBeenCalledWith(["a", "b"]);
    expect(container.querySelector("[data-selection-bar]")).toBeNull();
    confirmSpy.mockRestore();
  });

  it("未传批量回调时，多选创建副本回落到逐条 onFork，按目标顺序调用并清空多选", () => {
    // 刻意不传任何 onBatch*，只传单条回调。
    const onFork = vi.fn();
    const { container } = renderSidebar({ groups: mkGroups(), onFork });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.click(screen.getByLabelText("展开分组 本周重点"));

    fireEvent.click(screen.getByText("A"), { ctrlKey: true });
    fireEvent.click(screen.getByText("B"), { ctrlKey: true });
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-thread-row="a"]')!);

    fireEvent.click(screen.getByRole("menuitem", { name: "创建副本（2）" }));
    expect(onFork).toHaveBeenCalledTimes(2);
    expect(onFork).toHaveBeenNthCalledWith(1, "a");
    expect(onFork).toHaveBeenNthCalledWith(2, "b");
    expect(container.querySelector("[data-selection-bar]")).toBeNull();
  });

  it("键盘 Enter 与右键共用目标解析：多选时打开多选菜单，无选择时打开单选菜单", () => {
    const { container } = renderSidebar({ groups: mkGroups() });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.click(screen.getByLabelText("展开分组 本周重点"));

    fireEvent.click(screen.getByText("A"), { ctrlKey: true });
    fireEvent.click(screen.getByText("B"), { ctrlKey: true });
    const rowA = container.querySelector<HTMLElement>('[data-thread-row="a"]')!;
    fireEvent.keyDown(rowA, { key: "Enter" });

    expect(container.querySelector<HTMLElement>("[data-thread-menu]")!.textContent).toContain(
      "已选 2 个会话",
    );
    expect(screen.queryByRole("menuitem", { name: "重命名" })).toBeNull();
    expect(screen.getByRole("menuitem", { name: "创建副本（2）" })).toBeTruthy();
  });

  it("无选择时 Enter 打开单选会话菜单，重命名可用", () => {
    const { container } = renderSidebar({ groups: mkGroups() });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.click(screen.getByLabelText("展开分组 本周重点"));

    const rowA = container.querySelector<HTMLElement>('[data-thread-row="a"]')!;
    fireEvent.keyDown(rowA, { key: "Enter" });

    expect(container.querySelector("[data-selection-bar]")).toBeNull();
    expect(screen.getByRole("menuitem", { name: "重命名" })).toBeTruthy();
    expect(screen.getByRole("menuitem", { name: "创建副本" })).toBeTruthy();
  });

  it("置顶且在组框内的会话右键时只在被点击的那一行弹出单个菜单", () => {
    const pinnedA = { ...thread("a", "A", "/work/projA", "red"), pinned: true };
    const groupsWithPinnedA: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [pinnedA, { ...thread("b", "B", "/work/projA", "red"), pinned: false }],
        groups: [{ id: "grp-1", name: "登录模块", description: "", threadIds: ["a"] }],
      },
    ];
    const { container } = renderSidebar({ pinned: [pinnedA], groups: groupsWithPinnedA });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));

    const pinnedRow = container.querySelector<HTMLElement>('[data-pinned-row][data-thread-row="a"]')!;
    const groupRow = container.querySelector<HTMLElement>('[data-group-row][data-thread-row="a"]')!;
    expect(pinnedRow).toBeTruthy();
    expect(groupRow).toBeTruthy();

    fireEvent.contextMenu(pinnedRow);
    expect(container.querySelectorAll("[data-thread-menu]")).toHaveLength(1);
    expect(pinnedRow.getAttribute("aria-expanded")).toBe("true");
    expect(groupRow.getAttribute("aria-expanded")).toBe("false");
  });

  it("菜单打开期间目标会话全部消失时自动隐藏菜单，不留空壳", () => {
    const initial = sidebarProps({ groups: mkGroups() });
    seedAllExpanded(initial.groups);
    const { container, rerender } = render(<ThreadSidebar {...initial} />);
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-thread-row="a"]')!);
    expect(container.querySelector("[data-thread-menu]")).toBeTruthy();

    // 目标会话 a 从列表中移除后，菜单不得继续挂在屏幕上。
    rerender(
      <ThreadSidebar
        {...initial}
        groups={[
          {
            workspace: "/work/projA",
            exists: true,
            threads: [{ ...thread("c", "C", "/work/projA", "blue"), pinned: false }],
            groups: [],
          },
        ]}
      />,
    );
    expect(container.querySelector("[data-thread-menu]")).toBeNull();
  });
});

describe("ThreadSidebar Workspaces 区域与图标", () => {
  it("渲染 Workspaces 标题行，默认收起桌面搜索框，点击放大镜展开并聚焦", () => {
    const { container } = renderSidebar();
    const header = container.querySelector<HTMLElement>("[data-workspaces-header]");
    expect(header).not.toBeNull();
    expect(header!.textContent).toContain("工作区");
    expect(screen.queryByLabelText("搜索会话")).toBeNull();

    const toggle = screen.getByLabelText("搜索开关");
    expect(toggle.getAttribute("aria-expanded")).toBe("false");

    fireEvent.click(toggle);
    const input = screen.getByLabelText("搜索会话") as HTMLInputElement;
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(document.activeElement).toBe(input);

    // 输入内容后按一次 Escape 只清空，再按一次 Escape 收起。
    fireEvent.change(input, { target: { value: "alpha" } });
    fireEvent.keyDown(input, { key: "Escape" });
    expect(input.value).toBe("");
    expect(screen.queryByLabelText("搜索会话")).not.toBeNull();

    fireEvent.keyDown(input, { key: "Escape" });
    expect(screen.queryByLabelText("搜索会话")).toBeNull();
  });

  it("点击 Workspaces 标题行的添加工作区图标调用 onBrowse", () => {
    const props = sidebarProps();
    render(<ThreadSidebar {...props} />);
    fireEvent.click(screen.getByLabelText("添加工作区"));
    expect(props.onBrowse).toHaveBeenCalledTimes(1);
  });

  it("为每个工作区组头渲染文件夹图标", () => {
    const { container } = renderSidebar();
    const headers = Array.from(container.querySelectorAll<HTMLElement>("[data-ws-header]"));
    expect(headers.length).toBeGreaterThan(0);
    for (const h of headers) {
      expect(h.querySelector("[data-workspace-folder-icon]")).not.toBeNull();
    }
  });

  it("再次点击放大镜收起搜索框，并清空查询（不留下看不见的过滤）", () => {
    renderSidebar();
    const toggle = screen.getByLabelText("搜索开关");
    fireEvent.click(toggle);
    const input = screen.getByLabelText("搜索会话") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "alpha" } });

    // 已展开时再点一次：查询被清空、输入框收起。若只收起不清空，列表会继续被
    // 一个用户已经看不见的关键词过滤。
    fireEvent.click(toggle);
    expect(screen.queryByLabelText("搜索会话")).toBeNull();

    // 重新展开后输入框是空的，证明上面确实清了 query。
    fireEvent.click(toggle);
    expect((screen.getByLabelText("搜索会话") as HTMLInputElement).value).toBe("");
  });

  it("外部揭示请求会收起已展开的桌面搜索框", () => {
    const { rerender } = renderSidebar({ currentId: null });
    fireEvent.click(screen.getByLabelText("搜索开关"));
    expect(screen.queryByLabelText("搜索会话")).not.toBeNull();

    // revealRequest 清 query 的同时必须收搜索条：留着一条空搜索条会占掉列表高度，
    // 被揭示的目标行反而还要再滚一下才看得见。
    rerender(
      <ThreadSidebar
        {...sidebarProps({ currentId: "1", revealRequest: { threadId: "1", nonce: 7 } })}
      />,
    );
    expect(screen.queryByLabelText("搜索会话")).toBeNull();
  });

  it("手机端不渲染放大镜按钮（搜索框常驻展开）", () => {
    renderSidebar({ isMobile: true });
    expect(screen.queryByLabelText("搜索开关")).toBeNull();
    expect(screen.queryByLabelText("搜索会话")).not.toBeNull();
  });
});

describe("ThreadSidebar workspace collapse default and persistence", () => {
  it("collapses all workspaces by default when localStorage is empty", () => {
    const { container } = renderSidebar({}, { seedExpanded: false });
    expect(container.textContent).toContain("projA");
    expect(container.textContent).toContain("projB");
    expect(container.textContent).not.toContain("alpha-thread");
    expect(container.textContent).not.toContain("beta-thread");
    expect(container.querySelectorAll('[aria-label="Expand"]').length).toBe(2);
  });

  it("persists expanded workspaces across remounts", () => {
    const first = renderSidebar({}, { seedExpanded: false });
    fireEvent.click(first.container.querySelectorAll('[aria-label="Expand"]')[0]!);
    expect(first.container.textContent).toContain("alpha-thread");
    expect(first.container.textContent).not.toContain("beta-thread");
    expect(JSON.parse(localStorage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY)!)).toEqual([
      "/work/projA",
    ]);

    first.unmount();

    const second = renderSidebar({}, { seedExpanded: false });
    expect(second.container.textContent).toContain("alpha-thread");
    expect(second.container.textContent).not.toContain("beta-thread");
  });

  it("persists collapsing an expanded workspace", () => {
    localStorage.setItem(EXPANDED_WORKSPACES_STORAGE_KEY, JSON.stringify(["/work/projA"]));
    const { container } = renderSidebar({}, { seedExpanded: false });
    expect(container.textContent).toContain("alpha-thread");

    fireEvent.click(container.querySelector('[aria-label="Collapse"]')!);
    expect(container.textContent).not.toContain("alpha-thread");
    expect(JSON.parse(localStorage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY)!)).toEqual([]);
  });

  it("falls back to all collapsed when stored data is corrupt", () => {
    localStorage.setItem(EXPANDED_WORKSPACES_STORAGE_KEY, "{bad json");
    const { container } = renderSidebar({}, { seedExpanded: false });
    expect(container.textContent).not.toContain("alpha-thread");
    expect(container.textContent).not.toContain("beta-thread");
  });

  it("keeps new workspaces collapsed when groups arrive asynchronously after mount", () => {
    const { container, rerender } = renderSidebar({ groups: [] }, { seedExpanded: false });
    rerender(<ThreadSidebar {...sidebarProps({ groups })} />);
    expect(container.textContent).not.toContain("alpha-thread");
    expect(container.textContent).not.toContain("beta-thread");
  });

  it("does not overwrite persisted state while searching", () => {
    const { container } = renderSidebar({}, { seedExpanded: false });
    const input = openSearchBox();
    fireEvent.change(input, { target: { value: "alpha" } });
    expect(container.textContent).toContain("alpha-thread");
    expect(localStorage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY)).toBeNull();

    fireEvent.change(input, { target: { value: "" } });
    expect(container.textContent).not.toContain("alpha-thread");
  });

  it("auto-expands and persists the target workspace on revealRequest", () => {
    const { container, rerender } = renderSidebar({}, { seedExpanded: false });
    expect(container.textContent).not.toContain("beta-thread");

    rerender(
      <ThreadSidebar
        {...sidebarProps({ revealRequest: { threadId: "2", nonce: 1 } })}
      />,
    );
    expect(container.textContent).toContain("beta-thread");
    expect(container.textContent).not.toContain("alpha-thread");
    expect(JSON.parse(localStorage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY)!)).toEqual([
      "/work/projB",
    ]);
  });

  it("removes a workspace from persisted expanded set when removed via context menu", () => {
    localStorage.setItem(
      EXPANDED_WORKSPACES_STORAGE_KEY,
      JSON.stringify(["/work/projA", "/work/projB"]),
    );
    const onRemoveWorkspace = vi.fn();
    const { container } = renderSidebar({ onRemoveWorkspace }, { seedExpanded: false });
    const header = container.querySelector('[data-ws-header="/work/projA"]')!;
    fireEvent.contextMenu(header);
    const removeBtn = Array.from(container.querySelectorAll('[role="menuitem"]')).find((el) =>
      el.textContent?.includes("Remove"),
    )!;
    fireEvent.click(removeBtn);
    expect(onRemoveWorkspace).toHaveBeenCalledWith("/work/projA");
    expect(JSON.parse(localStorage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY)!)).toEqual([
      "/work/projB",
    ]);
  });
});

describe("ThreadSidebar WorkspaceActionsContext wiring", () => {
  it("takes every action from the provider when no action prop is passed", async () => {
    // 全部动作都由 Provider 提供：一个动作 prop 都不传。生产者不再逐层透传 26 个
    // 回调之后，这就是生产路径的真实形态，故它必须能独立工作。
    const onSelect = vi.fn();
    const onNew = vi.fn();
    const onOpenSettings = vi.fn();
    const actions: WorkspaceActions = {
      onSelect,
      onRename: vi.fn(),
      onDelete: vi.fn(),
      onFork: vi.fn(),
      onTogglePin: vi.fn(),
      onReorderPinned: vi.fn(),
      onSetTag: vi.fn(),
      onCreateGroup: vi.fn().mockResolvedValue(null),
      onUpdateGroup: vi.fn().mockResolvedValue(true),
      onSetGroupMembers: vi.fn().mockResolvedValue(true),
      onDeleteGroup: vi.fn().mockResolvedValue(true),
      onError: vi.fn(),
      onNew,
      onRemoveWorkspace: vi.fn(),
      onBrowse: vi.fn(),
      onOpenSettings,
      onLinkFolder: vi.fn(),
      onUnlinkFolder: vi.fn(),
    };
    seedAllExpanded(groups);
    render(
      // 只给数据/UI props，一个动作回调都不传。
      <WorkspaceActionsProvider value={actions}>
        <ThreadSidebar
          groups={groups}
          workspaces={[]}
          currentId={null}
          pinned={[]}
          statuses={new Map()}
          unread={new Map()}
          tagNames={DEFAULT_TAG_NAMES}
        />
      </WorkspaceActionsProvider>,
    );

    fireEvent.click(screen.getByText("alpha-thread"));
    expect(onSelect).toHaveBeenCalledWith("1");

    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    expect(onOpenSettings).toHaveBeenCalled();
  });

  it("keeps a capability entry hidden when neither prop nor provider supplies it", () => {
    // 能力项（这里是「移除看板」）缺失时必须表现为**入口不渲染**，而不是渲染一个
    // 点了没反应的按钮：Provider 里没有 `onRemoveKanban`、props 也没传，整项就该
    // 消失。这条守住 `{added && onRemoveKanban && (...)}` 这个渲染闸门。
    const kanbanGroups: WorkspaceGroup[] = [
      { workspace: "/work/projA", exists: true, threads: [] },
    ];
    const props = sidebarProps({ groups: kanbanGroups, workspaces: [], kanbanAdded: ["/work/projA"] });
    const { container } = render(<ThreadSidebar {...props} />);
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-ws-header="/work/projA"]')!);
    // 「打开看板」在（该项目已添加），但没有「移除看板」。
    expect(screen.queryByText("打开看板")).not.toBeNull();
    expect(screen.queryByText("移除看板")).toBeNull();
  });
});

describe("WorkspaceActions value stability", () => {
  it("hands consumers the identical value object across parent re-renders", () => {
    // 与 AppServices 同一条立论：value 身份恒定，无关重渲染才不会级联整棵侧栏。
    const actions: WorkspaceActions = sidebarActions();
    const seen: Array<WorkspaceActions | null> = [];
    function Probe() {
      seen.push(useOptionalWorkspaceActions());
      return null;
    }
    const { rerender } = render(
      <WorkspaceActionsProvider value={actions}>
        <Probe />
      </WorkspaceActionsProvider>,
    );
    rerender(
      <WorkspaceActionsProvider value={actions}>
        <Probe />
      </WorkspaceActionsProvider>,
    );
    expect(seen.length).toBeGreaterThan(1);
    for (const value of seen) expect(value).toBe(actions);
  });
});

/** 一份全字段的动作表，仅供稳定性用例使用。 */
function sidebarActions(): WorkspaceActions {
  const fn = (): void => {};
  return {
    onSelect: fn,
    onRename: fn,
    onDelete: fn,
    onFork: fn,
    onTogglePin: fn,
    onReorderPinned: fn,
    onSetTag: fn,
    onCreateGroup: async () => null,
    onUpdateGroup: async () => true,
    onSetGroupMembers: async () => true,
    onDeleteGroup: async () => true,
    onError: fn,
    onNew: fn,
    onRemoveWorkspace: fn,
    onBrowse: fn,
    onOpenSettings: fn,
    onLinkFolder: fn,
    onUnlinkFolder: fn,
  };
}

describe("ThreadSidebar bottom-right updater button", () => {
  it("renders no update button when updater is not supplied", () => {
    const { container } = render(<ThreadSidebar {...sidebarProps()} />);
    expect(container.querySelector("[data-update-button]")).toBeNull();
  });

  it("mounts the update button in an ml-auto container and wires onInstall", () => {
    const onInstall = vi.fn();
    const { container } = render(
      <ThreadSidebar
        {...sidebarProps({
          updater: {
            state: { phase: "available", version: "0.1.26", notes: null },
            onInstall,
          },
        })}
      />,
    );
    const button = container.querySelector<HTMLElement>("[data-update-button]");
    expect(button).not.toBeNull();
    expect(button!.closest(".ml-auto")).not.toBeNull();
    fireEvent.click(button!);
    expect(onInstall).toHaveBeenCalledTimes(1);
  });
});

describe("sidebar collapse button", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  });

  it("places the collapse button inside .app-titlebar on macOS Tauri desktop and triggers callback", () => {
    vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(
      "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15",
    );
    (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
    const onCollapseSidebar = vi.fn();

    render(<ThreadSidebar {...sidebarProps({ onCollapseSidebar })} />);

    const btn = document.querySelector<HTMLButtonElement>("[data-sidebar-collapse]");
    expect(btn).not.toBeNull();
    expect(btn!.closest(".app-titlebar")).not.toBeNull();
    expect(btn!.getAttribute("aria-label")).toBe("收起侧边栏");
    expect(btn!.getAttribute("title")).toBe("收起侧边栏 (⌘B)");

    fireEvent.click(btn!);
    expect(onCollapseSidebar).toHaveBeenCalledTimes(1);
  });

  it("places the collapse button in the brand row (outside .app-titlebar) on Windows", () => {
    vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
    );
    (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
    const onCollapseSidebar = vi.fn();

    render(<ThreadSidebar {...sidebarProps({ onCollapseSidebar })} />);

    const btn = document.querySelector<HTMLButtonElement>("[data-sidebar-collapse]");
    expect(btn).not.toBeNull();
    expect(btn!.closest(".app-titlebar")).toBeNull();
    expect(btn!.getAttribute("title")).toBe("收起侧边栏 (Ctrl+B)");

    fireEvent.click(btn!);
    expect(onCollapseSidebar).toHaveBeenCalledTimes(1);
  });

  it("places the collapse button in the brand row (outside .app-titlebar) in browser Web UI on macOS", () => {
    vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(
      "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36",
    );
    delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
    const onCollapseSidebar = vi.fn();

    render(<ThreadSidebar {...sidebarProps({ onCollapseSidebar })} />);

    const btn = document.querySelector<HTMLButtonElement>("[data-sidebar-collapse]");
    expect(btn).not.toBeNull();
    expect(btn!.closest(".app-titlebar")).toBeNull();

    fireEvent.click(btn!);
    expect(onCollapseSidebar).toHaveBeenCalledTimes(1);
  });

  it("does not render the collapse button on mobile or when onCollapseSidebar is omitted", () => {
    const onCollapseSidebar = vi.fn();
    const { rerender } = render(
      <ThreadSidebar {...sidebarProps({ isMobile: true, onCollapseSidebar })} />,
    );
    expect(document.querySelector("[data-sidebar-collapse]")).toBeNull();

    rerender(<ThreadSidebar {...sidebarProps({ isMobile: false })} />);
    expect(document.querySelector("[data-sidebar-collapse]")).toBeNull();
  });
});

describe("sidebar row rounded-lg geometry", () => {
  it("renders selected, multi-selected, pinned, and group-box thread rows with rounded-lg matching workspace headers", () => {
    const groupsWithBox: WorkspaceGroup[] = [
      {
        workspace: "/work/proj",
        exists: true,
        threads: [
          thread("t1", "Alpha", "/work/proj"),
          thread("t2", "Beta", "/work/proj"),
          thread("t3", "Grouped", "/work/proj"),
        ],
        groups: [{ id: "g1", name: "Core", description: "", threadIds: ["t3"] }],
      },
    ];
    const { container, getByLabelText } = renderSidebar({
      groups: groupsWithBox,
      pinned: [pinnedThread("p1", "Pinned")],
      currentId: "t1",
    });

    const wsHeader = container.querySelector<HTMLElement>('[data-ws-header="/work/proj"]')!;
    expect(wsHeader.className).toContain("rounded-lg");

    // Current active row
    const activeRow = container.querySelector<HTMLElement>('[data-thread-row="t1"]')!;
    expect(activeRow.getAttribute("aria-current")).toBe("true");
    expect(activeRow.className).toContain("rounded-lg");
    expect(activeRow.className).toContain("mx-1");
    expect(activeRow.className).toContain("bg-accent-tint");
    expect(activeRow.className).toContain("text-accent-fg");

    // Multi-selected row via Ctrl+click
    const secondRow = container.querySelector<HTMLElement>('[data-thread-row="t2"]')!;
    fireEvent.click(secondRow, { ctrlKey: true });
    expect(secondRow.className).toContain("rounded-lg");
    expect(secondRow.className).toContain("mx-1");
    expect(secondRow.className).toContain("ring-1");

    // Pinned row
    const pinnedRow = container.querySelector<HTMLElement>('[data-pinned-row][data-thread-row="p1"]')!;
    expect(pinnedRow.className).toContain("rounded-lg");
    expect(pinnedRow.className).toContain("mx-1");

    // Group-box member row
    fireEvent.click(getByLabelText("展开分组 Core"));
    const memberRow = container.querySelector<HTMLElement>('[data-thread-row="t3"]')!;
    expect(memberRow.className).toContain("rounded-lg");
    expect(memberRow.className).toContain("mx-1");
    expect(memberRow.parentElement?.className).toContain("py-1");
  });

  it("renders the project kanban entry row with rounded-lg and inset width without overflowing", () => {
    const { container } = renderSidebar({
      groups: [
        {
          workspace: "/work/a",
          exists: true,
          threads: [thread("t1", "Alpha", "/work/a")],
        },
      ],
      kanbanAdded: ["/work/a"],
      activeKanbanProject: "/work/a",
    });

    const kanbanRow = container.querySelector<HTMLElement>('[data-kanban-row="/work/a"]')!;
    expect(kanbanRow.getAttribute("aria-current")).toBe("page");
    expect(kanbanRow.className).toContain("rounded-lg");
    expect(kanbanRow.className).toContain("mx-1");
    expect(kanbanRow.className).toContain("w-[calc(100%-0.5rem)]");
    expect(kanbanRow.className.split(/\s+/)).not.toContain("w-full");
  });
});

describe("mobile pull-to-refresh", () => {
  function fireTouch(
    el: HTMLElement,
    type: "touchstart" | "touchmove" | "touchend",
    clientY: number,
  ) {
    const touch = { clientX: 50, clientY, identifier: 0, target: el };
    const ev = new Event(type, { bubbles: true, cancelable: true }) as Event & {
      touches: unknown[];
      changedTouches: unknown[];
    };
    Object.defineProperty(ev, "touches", { value: type === "touchend" ? [] : [touch] });
    Object.defineProperty(ev, "changedTouches", { value: [touch] });
    el.dispatchEvent(ev);
  }

  it("does not render indicator on desktop", () => {
    const { container } = render(
      <ThreadSidebar {...sidebarProps({ isMobile: false, onRefresh: vi.fn(async () => true) })} />,
    );
    expect(container.querySelector("[data-pull-refresh-indicator]")).toBeNull();
  });

  it("triggers onRefresh when pulled past threshold on mobile", async () => {
    vi.useFakeTimers();
    const onRefresh = vi.fn(async () => true);
    const { container } = render(
      <ThreadSidebar {...sidebarProps({ isMobile: true, onRefresh, refreshOffline: false })} />,
    );
    const indicator = container.querySelector<HTMLElement>("[data-pull-refresh-indicator]");
    expect(indicator).not.toBeNull();
    const scroller = indicator!.parentElement as HTMLElement;
    const pullRaw = PULL_START_DEADZONE_PX + PULL_THRESHOLD_PX * 2 + 12;

    act(() => {
      fireTouch(scroller, "touchstart", 100);
      fireTouch(scroller, "touchmove", 100 + pullRaw);
    });
    expect(indicator!.getAttribute("data-phase")).toBe("armed");

    act(() => {
      fireTouch(scroller, "touchend", 100 + pullRaw);
    });
    expect(onRefresh).toHaveBeenCalledTimes(1);
    expect(indicator!.getAttribute("data-phase")).toBe("refreshing");

    await act(async () => {
      await vi.advanceTimersByTimeAsync(MIN_REFRESH_DURATION_MS);
    });
    expect(indicator!.getAttribute("data-phase")).toBe("idle");
  });

  it("shows offline feedback without calling onRefresh when refreshOffline is true", () => {
    const onRefresh = vi.fn(async () => true);
    const { container } = render(
      <ThreadSidebar {...sidebarProps({ isMobile: true, onRefresh, refreshOffline: true })} />,
    );
    const indicator = container.querySelector<HTMLElement>("[data-pull-refresh-indicator]");
    const scroller = indicator!.parentElement as HTMLElement;
    const pullRaw = PULL_START_DEADZONE_PX + PULL_THRESHOLD_PX * 2 + 12;

    act(() => {
      fireTouch(scroller, "touchstart", 100);
      fireTouch(scroller, "touchmove", 100 + pullRaw);
      fireTouch(scroller, "touchend", 100 + pullRaw);
    });
    expect(onRefresh).not.toHaveBeenCalled();
    expect(indicator!.getAttribute("data-phase")).toBe("feedback");
  });
});
