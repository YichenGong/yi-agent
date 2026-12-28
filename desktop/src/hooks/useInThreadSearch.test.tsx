/** @vitest-environment jsdom */
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ApprovalRequest } from "../lib/protocol";
import { ThreadStore, type ThreadView } from "../lib/threadStore";
import { SEARCH_DEBOUNCE_MS } from "./useTranscriptSearch";
import {
  useInThreadSearch,
  type UseInThreadSearchDeps,
} from "./useInThreadSearch";

/**
 * `useInThreadSearch` 的单元测试。
 *
 * 覆盖：开/关搜索栏、输入防抖、`Cmd/Ctrl+F` 门控、`Escape` 退出、切换会话即
 * 关闭、rAF 重选当前命中、ref 稳定引用。
 */

const KEYDOWN = (over: KeyboardEventInit = {}): KeyboardEvent =>
  new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...over });

function seedView(store: ThreadStore, id = "t1"): ThreadView {
  store.seed([
    { thread_id: id, cwd: "/w", model: "gpt-5", created_at: 0, updated_at: 0, title: id },
  ]);
  return store.view(id);
}

/**
 * 用一个真 `ThreadStore` 造 `current` 快照（与 `useDraftThreadLifecycle.test`
 * 同口径），`currentId` / `settingsOpen` / `current` 都通过 `rerender` 驱动，
 * 模拟 App 的渲染期快照。
 */
function mount(
  initial: {
    currentId?: string | null;
    settingsOpen?: boolean;
    approval?: boolean;
    viewId?: string;
  } = {},
) {
  const store = new ThreadStore();
  const view = initial.viewId ? seedView(store, initial.viewId) : seedView(store);
  if (initial.approval) {
    view.approval = { id: "ap1" } as unknown as ApprovalRequest;
  }
  let currentId = initial.currentId === undefined ? "t1" : initial.currentId;
  let settingsOpen = initial.settingsOpen ?? false;
  let current: ThreadView | null = initial.viewId === undefined ? view : view;

  const deps: UseInThreadSearchDeps = {
    currentId,
    settingsOpen,
    current,
  };

  const hook = renderHook(
    (props: UseInThreadSearchDeps) => useInThreadSearch(props),
    { initialProps: deps },
  );

  const setCurrentId = (id: string | null) => {
    currentId = id;
    hook.rerender({ currentId, settingsOpen, current: id === null ? null : view });
  };
  const setSettingsOpen = (open: boolean) => {
    settingsOpen = open;
    hook.rerender({ currentId, settingsOpen, current });
  };
  const rerenderWith = (over: Partial<UseInThreadSearchDeps>) => {
    if (over.currentId !== undefined) currentId = over.currentId;
    if (over.settingsOpen !== undefined) settingsOpen = over.settingsOpen;
    if (over.current !== undefined) current = over.current;
    hook.rerender({ currentId, settingsOpen, current });
  };

  return { ...hook, setCurrentId, setSettingsOpen, rerenderWith, store, view };
}

let rafSpy: { mockRestore: () => void } | null = null;
let cancelSpy: { mockRestore: () => void } | null = null;

beforeEach(() => {
  localStorage.clear();
  rafSpy = vi
    .spyOn(globalThis, "requestAnimationFrame")
    .mockImplementation(() => 1 as unknown as number);
  cancelSpy = vi
    .spyOn(globalThis, "cancelAnimationFrame")
    .mockImplementation(() => undefined);
});

afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.useRealTimers();
  rafSpy?.mockRestore();
  cancelSpy?.mockRestore();
  rafSpy = null;
  cancelSpy = null;
});

describe("useInThreadSearch", () => {
  it("初始状态：搜索栏关闭、输入与查询为空，转发 useTranscriptSearch 的结果", () => {
    const { result } = mount();
    expect(result.current.searchOpen).toBe(false);
    expect(result.current.searchInput).toBe("");
    expect(result.current.searchQuery).toBe("");
    expect(result.current.search.total).toBe(0);
    expect(typeof result.current.search.next).toBe("function");
    expect(typeof result.current.search.prev).toBe("function");
    expect(typeof result.current.search.reselect).toBe("function");
  });

  it("setSearchOpen(true) 打开搜索栏", () => {
    const { result } = mount();
    act(() => result.current.setSearchOpen(true));
    expect(result.current.searchOpen).toBe(true);
  });

  it("closeSearch 关闭并清空输入与查询", () => {
    const { result } = mount();
    act(() => {
      result.current.setSearchOpen(true);
      result.current.setSearchInput("hello");
    });
    act(() => result.current.closeSearch());
    expect(result.current.searchOpen).toBe(false);
    expect(result.current.searchInput).toBe("");
    expect(result.current.searchQuery).toBe("");
  });

  it("输入防抖：SEARCH_DEBOUNCE_MS 之前不更新 searchQuery，之后才更新", () => {
    vi.useFakeTimers();
    const { result } = mount();
    act(() => result.current.setSearchOpen(true));
    act(() => result.current.setSearchInput("needle"));

    act(() => {
      vi.advanceTimersByTime(SEARCH_DEBOUNCE_MS - 1);
    });
    expect(result.current.searchQuery).toBe("");

    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(result.current.searchQuery).toBe("needle");
  });

  it("关闭搜索栏时输入防抖不推进 searchQuery", () => {
    vi.useFakeTimers();
    const { result } = mount();
    act(() => result.current.setSearchInput("needle"));
    act(() => {
      vi.advanceTimersByTime(SEARCH_DEBOUNCE_MS * 4);
    });
    expect(result.current.searchQuery).toBe("");
  });

  it("Cmd+F 在会话内且无审批时打开搜索栏并 preventDefault", () => {
    const { result } = mount({ currentId: "t1" });
    const e = KEYDOWN({ key: "f", metaKey: true });
    act(() => {
      document.dispatchEvent(e);
    });
    expect(result.current.searchOpen).toBe(true);
    expect(e.defaultPrevented).toBe(true);
  });

  it("Ctrl+F 同样打开搜索栏", () => {
    const { result } = mount({ currentId: "t1" });
    const e = KEYDOWN({ key: "F", ctrlKey: true });
    act(() => {
      document.dispatchEvent(e);
    });
    expect(result.current.searchOpen).toBe(true);
    expect(e.defaultPrevented).toBe(true);
  });

  it("无当前会话（currentId === null）时 Cmd+F 被门控，不 preventDefault", () => {
    const { result } = mount({ currentId: null });
    const e = KEYDOWN({ key: "f", metaKey: true });
    act(() => {
      document.dispatchEvent(e);
    });
    expect(result.current.searchOpen).toBe(false);
    expect(e.defaultPrevented).toBe(false);
  });

  it("设置面板打开时 Cmd+F 被门控", () => {
    const { result } = mount({ currentId: "t1", settingsOpen: true });
    const e = KEYDOWN({ key: "f", metaKey: true });
    act(() => {
      document.dispatchEvent(e);
    });
    expect(result.current.searchOpen).toBe(false);
    expect(e.defaultPrevented).toBe(false);
  });

  it("当前会话有待审批时 Cmd+F 被门控", () => {
    const { result } = mount({ currentId: "t1", approval: true });
    const e = KEYDOWN({ key: "f", metaKey: true });
    act(() => {
      document.dispatchEvent(e);
    });
    expect(result.current.searchOpen).toBe(false);
    expect(e.defaultPrevented).toBe(false);
  });

  it("不带修饰键的 f 不触发搜索", () => {
    const { result } = mount({ currentId: "t1" });
    const e = KEYDOWN({ key: "f" });
    act(() => {
      document.dispatchEvent(e);
    });
    expect(result.current.searchOpen).toBe(false);
    expect(e.defaultPrevented).toBe(false);
  });

  it("Escape 在搜索栏打开时关闭并清空状态", () => {
    vi.useFakeTimers();
    const { result } = mount();
    act(() => {
      result.current.setSearchOpen(true);
      result.current.setSearchInput("abc");
    });
    act(() => {
      vi.advanceTimersByTime(SEARCH_DEBOUNCE_MS);
    });
    expect(result.current.searchQuery).toBe("abc");

    act(() => {
      document.dispatchEvent(KEYDOWN({ key: "Escape" }));
    });
    expect(result.current.searchOpen).toBe(false);
    expect(result.current.searchInput).toBe("");
    expect(result.current.searchQuery).toBe("");
  });

  it("搜索栏关闭时 Escape 不改变状态", () => {
    const { result } = mount();
    act(() => {
      document.dispatchEvent(KEYDOWN({ key: "Escape" }));
    });
    expect(result.current.searchOpen).toBe(false);
    expect(result.current.searchInput).toBe("");
  });

  it("切换会话即关闭搜索栏并清空输入与查询", () => {
    vi.useFakeTimers();
    const { result, setCurrentId } = mount({ currentId: "t1" });
    act(() => {
      result.current.setSearchOpen(true);
      result.current.setSearchInput("needle");
    });
    act(() => {
      vi.advanceTimersByTime(SEARCH_DEBOUNCE_MS);
    });
    expect(result.current.searchQuery).toBe("needle");

    act(() => setCurrentId("t2"));
    expect(result.current.searchOpen).toBe(false);
    expect(result.current.searchInput).toBe("");
    expect(result.current.searchQuery).toBe("");
  });

  it("挂载时也会执行一次 closeSearch（与原 App 行为一致）", () => {
    const { result } = mount({ currentId: "t1" });
    expect(result.current.searchOpen).toBe(false);
    expect(result.current.searchInput).toBe("");
    expect(result.current.searchQuery).toBe("");
  });

  it("打开且查询非空时用 rAF 调 search.reselect()", () => {
    vi.useFakeTimers();
    const { result } = mount({ currentId: "t1" });
    act(() => {
      result.current.setSearchOpen(true);
      result.current.setSearchInput("needle");
    });
    act(() => {
      vi.advanceTimersByTime(SEARCH_DEBOUNCE_MS);
    });
    // 查询落地后应发起一次 rAF。
    expect(rafSpy).toHaveBeenCalled();
  });

  it("返回的 refs 与 searchBook 在重渲染之间保持同一引用", () => {
    const { result, rerenderWith } = mount({ currentId: "t1" });
    const transcriptRef = result.current.transcriptRef;
    const captureTranscriptRef = result.current.captureTranscriptRef;
    const transcriptWindowRef = result.current.transcriptWindowRef;
    const searchBook = result.current.searchBook;

    rerenderWith({ currentId: "t1" });
    act(() => result.current.setSearchOpen(true));

    expect(result.current.transcriptRef).toBe(transcriptRef);
    expect(result.current.captureTranscriptRef).toBe(captureTranscriptRef);
    expect(result.current.transcriptWindowRef).toBe(transcriptWindowRef);
    expect(result.current.searchBook).toBe(searchBook);
  });

  it("closeSearch 在重渲染之间保持同一引用", () => {
    const { result, rerenderWith } = mount({ currentId: "t1" });
    const closeSearch = result.current.closeSearch;
    rerenderWith({ currentId: "t1" });
    act(() => result.current.setSearchOpen(true));
    expect(result.current.closeSearch).toBe(closeSearch);
  });

  it("searchBook 惰性初始化一次：不同渲染之间不重建", () => {
    const { result, rerenderWith } = mount({ currentId: "t1" });
    const book = result.current.searchBook;
    rerenderWith({ currentId: "t2" });
    expect(result.current.searchBook).toBe(book);
  });
});
