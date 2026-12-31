/** @vitest-environment jsdom */
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { PendingAttachment } from "../lib/attachmentLimits";
import type { PendingQuote } from "../lib/textQuoteAnchor";
import { DRAFT_ATTACHMENT_KEY, type DraftThread } from "../lib/draftThread";
import type { RpcClient } from "../lib/rpc";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import { ThreadStore, type ThreadView } from "../lib/threadStore";
import { resetNewThreadDefaultsCache } from "../lib/newThreadDefaults";
import type { ThreadMode } from "../lib/threadPermissionMode";
import type { Workspace } from "../lib/protocol";
import {
  useDraftThreadLifecycle,
  type UseDraftThreadLifecycleDeps,
} from "./useDraftThreadLifecycle";

/**
 * `useDraftThreadLifecycle` 的单元测试。
 *
 * 与 `useThreadMutations.test.tsx` 同口径：跑**真** `ThreadStore` 与真
 * `readNewThreadDefaults` / `patchNewThreadDefaults` / `resolveDraftCwd`，
 * 只把 React 状态 setter、旁支/轨迹的重置句柄换成记录器——语义都在
 * 草稿对象、`localStorage` 记忆与这些副作用调用上，假掉它们只会把断言变成
 * 「我调用了我自己」。
 */

const DEFAULTS_KEY = (slot: Slot) => `yi-agent.newThreadDefaults:${slot}`;

interface Harness {
  deps: UseDraftThreadLifecycleDeps;
  store: ThreadStore;
  draftThreadRef: { current: DraftThread | null };
  pending: { current: Record<string, PendingAttachment[]> };
  pendingQuotes: { current: Record<string, PendingQuote[]> };
  setDraftThread: ReturnType<typeof vi.fn>;
  setDraftError: ReturnType<typeof vi.fn>;
  setPending: ReturnType<typeof vi.fn>;
  setKanbanProject: ReturnType<typeof vi.fn>;
  setCurrentId: ReturnType<typeof vi.fn>;
  setPanelOpen: ReturnType<typeof vi.fn>;
  closeSide: ReturnType<typeof vi.fn>;
  bumpNavRev: ReturnType<typeof vi.fn>;
  closeTrace: ReturnType<typeof vi.fn>;
  ensureDraftCwd: ReturnType<typeof vi.fn>;
  focusSlot: ReturnType<typeof vi.fn>;
  ensureSlotConnected: ReturnType<typeof vi.fn>;
  request: ReturnType<typeof vi.fn>;
}

function makeHarness(
  overrides: {
    current?: ThreadView | null;
    workspaces?: Workspace[];
    initialPending?: Record<string, PendingAttachment[]>;
    initialPendingQuotes?: Record<string, PendingQuote[]>;
    initialDraft?: DraftThread | null;
    slot?: Slot;
    client?: RpcClient | null;
    workspacesBySlot?: Partial<Record<Slot, Workspace[]>>;
  } = {},
): Harness {
  const store = new ThreadStore();
  const draftThreadRef = { current: overrides.initialDraft ?? null };
  const pending = { current: overrides.initialPending ?? {} };
  const pendingQuotes = { current: overrides.initialPendingQuotes ?? {} };
  const setDraftThread = vi.fn();
  const setDraftError = vi.fn();
  const setPending = vi.fn(
    (
      update: (
        prev: Record<string, PendingAttachment[]>,
      ) => Record<string, PendingAttachment[]>,
    ) => {
      pending.current = update(pending.current);
    },
  );
  const setPendingQuotes = vi.fn(
    (
      update: (
        prev: Record<string, PendingQuote[]>,
      ) => Record<string, PendingQuote[]>,
    ) => {
      pendingQuotes.current = update(pendingQuotes.current);
    },
  );
  const setKanbanProject = vi.fn();
  const setCurrentId = vi.fn();
  const setPanelOpen = vi.fn();
  const closeSide = vi.fn();
  const bumpNavRev = vi.fn();
  const closeTrace = vi.fn();
  const request = vi.fn();
  const client = overrides.client === undefined
    ? ({ request } as unknown as RpcClient)
    : overrides.client;
  const ensureDraftCwd = vi.fn(async () => null as string | null);
  const activeSlotRef = { current: overrides.slot ?? LOCAL_SLOT };
  const focusSlot = vi.fn((slot: Slot) => {
    activeSlotRef.current = slot;
  });
  const ensureSlotConnected = vi.fn(async () => null);

  const deps: UseDraftThreadLifecycleDeps = {
    activeSlotRef,
    clientRef: { current: client },
    current: overrides.current ?? null,
    draftThreadRef,
    ensureDraftCwdRef: { current: ensureDraftCwd },
    focusSlot,
    ensureSlotConnected,
    workspacesForSlot: (slot) =>
      overrides.workspacesBySlot?.[slot] ??
      (slot === (overrides.slot ?? LOCAL_SLOT) ? (overrides.workspaces ?? []) : []),
    sess: {
      workspaces: overrides.workspaces ?? [],
      setCurrentId,
      setPanelOpen,
    },
    setDraftError,
    setDraftThread,
    setKanbanProject,
    setPending,
    setPendingQuotes,
    sideSessionRef: { current: { closeSide } },
    bumpNavRev,
    store,
    trace: { controller: { close: closeTrace } },
    get draftAttachments() {
      return pending.current[DRAFT_ATTACHMENT_KEY] ?? [];
    },
    get draftQuotes() {
      return pendingQuotes.current[DRAFT_ATTACHMENT_KEY] ?? [];
    },
  };

  return {
    deps,
    store,
    draftThreadRef,
    pending,
    pendingQuotes,
    setDraftThread,
    setDraftError,
    setPending,
    setKanbanProject,
    setCurrentId,
    setPanelOpen,
    closeSide,
    bumpNavRev,
    closeTrace,
    ensureDraftCwd,
    focusSlot,
    ensureSlotConnected,
    request,
  };
}

/** 让 `browseDraftWorkspace` / `changeDraftModel` 的 then 链收尾（纯微任务）。 */
async function flush(): Promise<void> {
  await act(async () => {
    for (let i = 0; i < 8; i += 1) await Promise.resolve();
  });
}

function attachment(over: Partial<PendingAttachment> = {}): PendingAttachment {
  return { path: "/a/b.txt", name: "b.txt", size: 3, kind: "document", ...over };
}

function readDefaults(slot: Slot = LOCAL_SLOT) {
  const raw = localStorage.getItem(DEFAULTS_KEY(slot));
  return raw === null ? null : JSON.parse(raw);
}

function writeDraftThread(store: ThreadStore, id = "t1", cwd = "/w"): ThreadView {
  store.seed([
    { thread_id: id, cwd, model: "gpt-5", created_at: 0, updated_at: 0, title: id },
  ]);
  return store.view(id);
}

beforeEach(() => {
  localStorage.clear();
  resetNewThreadDefaultsCache();
});

afterEach(() => {
  cleanup();
  localStorage.clear();
  resetNewThreadDefaultsCache();
});

describe("useDraftThreadLifecycle", () => {
  describe("enterDraftThread", () => {
    it("initializes draft from remembered defaults and the resolved workspace", () => {
      const workspaces: Workspace[] = [
        { path: "/w1", exists: true },
        { path: "/remembered", exists: true },
        { path: "/w2", exists: true },
      ];
      localStorage.setItem(
        DEFAULTS_KEY(LOCAL_SLOT),
        JSON.stringify({
          cwd: "/remembered",
          mode: "yolo",
          modelRef: "model-ref",
          reasoningEffort: "high",
        }),
      );
      const h = makeHarness({ workspaces });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.enterDraftThread());

      expect(h.draftThreadRef.current).toEqual({
        slot: LOCAL_SLOT,
        cwd: "/remembered",
        mode: "yolo",
        modelRef: "model-ref",
        reasoningEffort: "high",
        text: "",
        links: [],
        persistentMode: false,
      });
      expect(h.setDraftThread).toHaveBeenCalledWith(h.draftThreadRef.current);
      expect(h.setDraftError).toHaveBeenCalledWith(null);
    });

    it("falls back to normal mode, null model/effort and the first existing workspace", () => {
      const h = makeHarness({
        workspaces: [
          { path: "/gone", exists: false },
          { path: "/first", exists: true },
        ],
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.enterDraftThread());

      expect(h.draftThreadRef.current).toMatchObject({
        cwd: "/first",
        mode: "normal",
        modelRef: null,
        reasoningEffort: null,
        text: "",
        links: [],
      });
    });

    it("prefers the current thread cwd, then explicit preferredCwd, then remembered cwd", () => {
      const store = new ThreadStore();
      const currentView = writeDraftThread(store, "t1", "/cur");
      const workspaces: Workspace[] = [
        { path: "/cur", exists: true },
        { path: "/remembered", exists: true },
        { path: "/explicit", exists: true },
      ];
      localStorage.setItem(
        DEFAULTS_KEY(LOCAL_SLOT),
        JSON.stringify({ cwd: "/remembered" }),
      );

      const withCurrent = makeHarness({ current: currentView, workspaces });
      const first = renderHook(() => useDraftThreadLifecycle(withCurrent.deps));
      act(() => first.result.current.enterDraftThread());
      expect(withCurrent.draftThreadRef.current?.cwd).toBe("/cur");

      const withPreferred = makeHarness({ current: null, workspaces });
      const second = renderHook(() => useDraftThreadLifecycle(withPreferred.deps));
      act(() => second.result.current.enterDraftThread("/explicit"));
      expect(withPreferred.draftThreadRef.current?.cwd).toBe("/explicit");

      const rememberedOnly = makeHarness({ current: null, workspaces });
      const third = renderHook(() => useDraftThreadLifecycle(rememberedOnly.deps));
      act(() => third.result.current.enterDraftThread());
      expect(rememberedOnly.draftThreadRef.current?.cwd).toBe("/remembered");

      const noneAvailable = makeHarness({ current: null, workspaces: [] });
      const fourth = renderHook(() => useDraftThreadLifecycle(noneAvailable.deps));
      act(() => fourth.result.current.enterDraftThread());
      expect(noneAvailable.draftThreadRef.current?.cwd).toBeNull();
    });

    it("clears selection, side session, panel, trace and kanban project", () => {
      const h = makeHarness();
      writeDraftThread(h.store, "t1", "/w");
      h.store.select("t1");
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.enterDraftThread());

      expect(h.store.currentId).toBeNull();
      expect(h.setCurrentId).toHaveBeenCalledWith(null);
      expect(h.closeSide).toHaveBeenCalledWith("new-draft");
      // 进入草稿也是一次导航：`navRev` 递增让旧会话桶里的 `side_chat` 标签收敛
      // （spec §4.2.4；`opening` 阶段或打开失败后 `prevSideIdRef` 捕不到）。
      expect(h.bumpNavRev).toHaveBeenCalledTimes(1);
      expect(h.setPanelOpen).toHaveBeenCalledWith(false);
      expect(h.closeTrace).toHaveBeenCalledTimes(1);
      expect(h.setKanbanProject).toHaveBeenLastCalledWith(null);
    });

    it("clears the draft pending attachments while preserving other threads' keys", () => {
      const h = makeHarness({
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/draft.txt" })],
          t1: [attachment({ path: "/t1.txt" })],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.enterDraftThread());

      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([]);
      expect(h.pending.current.t1).toEqual([attachment({ path: "/t1.txt" })]);
    });

    it("clears the draft pending quotes while preserving other threads' keys", () => {
      const quote: PendingQuote = {
        id: "q1",
        itemId: "a1",
        text: "draft quote",
        textOffset: 0,
      };
      const other: PendingQuote = {
        id: "q2",
        itemId: "a2",
        text: "other quote",
        textOffset: 1,
      };
      const h = makeHarness({
        initialPendingQuotes: {
          [DRAFT_ATTACHMENT_KEY]: [quote],
          t1: [other],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.enterDraftThread());

      expect(h.pendingQuotes.current[DRAFT_ATTACHMENT_KEY]).toEqual([]);
      expect(h.pendingQuotes.current.t1).toEqual([other]);
    });
  });

  describe("draft field updates", () => {
    it("updateDraft syncs the ref and state, and no-ops without a draft", () => {
      const h = makeHarness({
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "",
          links: [],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.updateDraft((d) => ({ ...d, text: "hello" })));
      expect(h.draftThreadRef.current?.text).toBe("hello");
      expect(h.setDraftThread).toHaveBeenLastCalledWith(h.draftThreadRef.current);

      // 连续调用必须读到最新值（ref 同步而不是等下个渲染）。
      act(() => {
        result.current.updateDraft((d) => ({ ...d, text: `${d.text}!` }));
      });
      expect(h.draftThreadRef.current?.text).toBe("hello!");

      // 无草稿时静默不写。
      const empty = makeHarness();
      const other = renderHook(() => useDraftThreadLifecycle(empty.deps));
      act(() => other.result.current.updateDraft((d) => ({ ...d, text: "x" })));
      expect(empty.draftThreadRef.current).toBeNull();
      expect(empty.setDraftThread).not.toHaveBeenCalled();
    });

    it("changeDraftWorkspace remembers the cwd and keeps the old one on null", () => {
      const h = makeHarness({
        initialDraft: {
          cwd: "/old",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "",
          links: [],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.changeDraftWorkspace("/new"));
      expect(h.draftThreadRef.current?.cwd).toBe("/new");
      expect(readDefaults()).toMatchObject({ cwd: "/new" });

      act(() => result.current.changeDraftWorkspace(null));
      expect(h.draftThreadRef.current?.cwd).toBe("/new");
      expect(readDefaults()).toMatchObject({ cwd: "/new" });
    });

    it("changeDraftMode updates the draft and remembers the mode", () => {
      const h = makeHarness({
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "",
          links: [],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.changeDraftMode("yolo" as ThreadMode));

      expect(h.draftThreadRef.current?.mode).toBe("yolo");
      expect(readDefaults()).toMatchObject({ mode: "yolo" });
    });

    it("changeDraftEffort updates the draft and remembers the effort", () => {
      const h = makeHarness({
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "",
          links: [],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.changeDraftEffort("medium"));

      expect(h.draftThreadRef.current?.reasoningEffort).toBe("medium");
      expect(readDefaults()).toMatchObject({ reasoningEffort: "medium" });
    });

    it("changeDraftModel remembers the ref and skips effort cleanup without a client", () => {
      const h = makeHarness({
        client: null,
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: "old",
          reasoningEffort: "high",
          text: "",
          links: [],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.changeDraftModel("new-model", "gpt-x"));

      expect(h.draftThreadRef.current?.modelRef).toBe("new-model");
      expect(readDefaults()).toMatchObject({ modelRef: "new-model" });
    });

    it("changeDraftModel clears a remembered unsupported effort for the new model", async () => {
      localStorage.setItem(
        DEFAULTS_KEY(LOCAL_SLOT),
        JSON.stringify({ modelRef: "old", reasoningEffort: "max" }),
      );
      const h = makeHarness({
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: "old",
          reasoningEffort: "max",
          text: "",
          links: [],
        },
      });
      h.request.mockResolvedValueOnce({
        models: [
          {
            name: "new",
            provider: "openai",
            api_url: "",
            model: "gpt-x",
            api_style: "responses",
            has_key: true,
            api_key_masked: "***",
            reasoning_capabilities: {
              responses: { supported: ["low"], probed_at: 1 },
            },
          },
        ],
        default_model: "new",
        subagent_model: null,
        subagent_role_models: {},
        effective: null,
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.changeDraftModel("new", "gpt-x"));
      await flush();

      expect(h.request).toHaveBeenCalledWith("model/list", {});
      expect(readDefaults()).toMatchObject({ modelRef: "new", reasoningEffort: null });
      expect(h.draftThreadRef.current?.reasoningEffort).toBeNull();
    });
  });

  describe("dismissDraftError", () => {
    it("clears the draft error", () => {
      const h = makeHarness();
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.dismissDraftError());

      expect(h.setDraftError).toHaveBeenCalledWith(null);
    });
  });

  describe("clearDraftState", () => {
    it("resets draft thread/ref, draft error, and only the draft pending list", () => {
      const h = makeHarness({
        initialDraft: {
          cwd: "/w",
          mode: "yolo",
          modelRef: "m",
          reasoningEffort: "high",
          text: "draft text",
          links: [],
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/draft.txt" })],
          t1: [attachment({ path: "/t1.txt" })],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.clearDraftState());

      expect(h.draftThreadRef.current).toBeNull();
      expect(h.setDraftThread).toHaveBeenCalledWith(null);
      expect(h.setDraftError).toHaveBeenCalledWith(null);
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([]);
      expect(h.pending.current.t1).toEqual([attachment({ path: "/t1.txt" })]);
    });

    it("clears the draft pending quotes on clearDraftState", () => {
      const quote: PendingQuote = {
        id: "q1",
        itemId: "a1",
        text: "draft quote",
        textOffset: 0,
      };
      const other: PendingQuote = {
        id: "q2",
        itemId: "a2",
        text: "other quote",
        textOffset: 1,
      };
      const h = makeHarness({
        initialPendingQuotes: {
          [DRAFT_ATTACHMENT_KEY]: [quote],
          t1: [other],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.clearDraftState());

      expect(h.pendingQuotes.current[DRAFT_ATTACHMENT_KEY]).toEqual([]);
      expect(h.pendingQuotes.current.t1).toEqual([other]);
    });

    it("leaves pending untouched (same reference) when no draft attachments exist", () => {
      const other = [attachment({ path: "/t1.txt" })];
      const h = makeHarness({ initialPending: { t1: other } });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.clearDraftState());

      expect(h.setPending).toHaveBeenCalledTimes(1);
      // updater 返回同一个对象：没有 `__draft__` 键时不制造新 map。
      const updater = h.setPending.mock.calls[0]?.[0] as (
        prev: Record<string, PendingAttachment[]>,
      ) => Record<string, PendingAttachment[]>;
      const prev = { t1: other };
      expect(updater(prev)).toBe(prev);
      expect(h.pending.current).toEqual({ t1: other });
    });
  });

  describe("setKanbanProjectSafe", () => {
    it("keeps the draft when closing the kanban (null)", () => {
      const draft: DraftThread = {
        cwd: "/w",
        mode: "normal",
        modelRef: null,
        reasoningEffort: null,
        text: "keep me",
        links: [],
      };
      const h = makeHarness({ initialDraft: draft });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.setKanbanProjectSafe(null));

      expect(h.draftThreadRef.current).toBe(draft);
      expect(h.setDraftThread).not.toHaveBeenCalled();
      expect(h.setKanbanProject).toHaveBeenCalledWith(null);
    });

    it("clears an empty draft and opens the kanban project for a non-null cwd", () => {
      const h = makeHarness({
        workspaces: [{ path: "/w", exists: true }],
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "",
          links: [],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.setKanbanProjectSafe("/w"));

      expect(h.draftThreadRef.current).toBeNull();
      expect(h.setDraftThread).toHaveBeenCalledWith(null);
      expect(h.setKanbanProject).toHaveBeenCalledWith("/w");

      // 空草稿未被暂存：再次进入按默认值重新解析空白草稿。
      act(() => result.current.enterDraftThread());
      expect(h.draftThreadRef.current?.text).toBe("");
      expect(h.draftThreadRef.current?.links).toEqual([]);
    });

    it("stashes a non-empty draft (attachment only) when opening the kanban and restores it on re-entry", () => {
      const h = makeHarness({
        workspaces: [{ path: "/w", exists: true }],
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "",
          links: [],
        },
        initialPending: { [DRAFT_ATTACHMENT_KEY]: [attachment()] },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.setKanbanProjectSafe("/w"));

      expect(h.draftThreadRef.current).toBeNull();
      expect(h.setDraftThread).toHaveBeenCalledWith(null);
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([attachment()]);
      expect(h.setKanbanProject).toHaveBeenCalledWith("/w");

      act(() => result.current.enterDraftThread());
      expect(h.draftThreadRef.current).toEqual({
        slot: LOCAL_SLOT,
        cwd: "/w",
        mode: "normal",
        modelRef: null,
        reasoningEffort: null,
        text: "",
        links: [],
      });
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([attachment()]);
    });
  });

  describe("leaveDraftThread and draft restoration", () => {
    it("stashes a non-empty draft on leaveDraftThread and restores it on enterDraftThread()", () => {
      const h = makeHarness({
        workspaces: [{ path: "/w", exists: true }, { path: "/other", exists: true }],
        initialDraft: {
          cwd: "/w",
          mode: "yolo",
          modelRef: "claude",
          reasoningEffort: "high",
          text: "unfinished prompt",
          links: [{ id: "l1", start: 0, end: 4, label: "@doc", url: "https://example.com" }],
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/draft.pdf" })],
        },
        initialPendingQuotes: {
          [DRAFT_ATTACHMENT_KEY]: [
            { id: "q1", itemId: "i1", text: "quoted", textOffset: 0 },
          ],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.leaveDraftThread());

      expect(h.draftThreadRef.current).toBeNull();
      expect(h.setDraftThread).toHaveBeenLastCalledWith(null);
      expect(h.setDraftError).toHaveBeenLastCalledWith(null);
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([
        attachment({ path: "/draft.pdf" }),
      ]);
      expect(h.pendingQuotes.current[DRAFT_ATTACHMENT_KEY]).toHaveLength(1);

      // Subsequent thread switches call leaveDraftThread while draftThread is null:
      // must NOT discard the stashed draft.
      act(() => result.current.leaveDraftThread());

      act(() => result.current.enterDraftThread());

      expect(h.draftThreadRef.current).toEqual({
        slot: LOCAL_SLOT,
        cwd: "/w",
        mode: "yolo",
        modelRef: "claude",
        reasoningEffort: "high",
        text: "unfinished prompt",
        links: [{ id: "l1", start: 0, end: 4, label: "@doc", url: "https://example.com" }],
      });
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([
        attachment({ path: "/draft.pdf" }),
      ]);
      expect(h.pendingQuotes.current[DRAFT_ATTACHMENT_KEY]).toHaveLength(1);
    });

    it("stashes a draft that has only attachments or quotes when leaving", () => {
      const h = makeHarness({
        workspaces: [{ path: "/w", exists: true }],
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "",
          links: [],
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/only-file.pdf" })],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.leaveDraftThread());
      act(() => result.current.enterDraftThread());

      expect(h.draftThreadRef.current?.cwd).toBe("/w");
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([
        attachment({ path: "/only-file.pdf" }),
      ]);
    });

    it("does not stash an empty draft on leaveDraftThread so next entry resolves fresh defaults", () => {
      const store = new ThreadStore();
      const currentView = writeDraftThread(store, "t2", "/new-cur");
      const h = makeHarness({
        current: currentView,
        workspaces: [{ path: "/old", exists: true }, { path: "/new-cur", exists: true }],
        initialDraft: {
          cwd: "/old",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "   ",
          links: [],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.leaveDraftThread());
      act(() => result.current.enterDraftThread());

      expect(h.draftThreadRef.current?.cwd).toBe("/new-cur");
      expect(h.draftThreadRef.current?.text).toBe("");
    });

    it("keeps active draft intact when enterDraftThread() is called again without preferredCwd", () => {
      const h = makeHarness({
        workspaces: [{ path: "/w", exists: true }],
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "keep typing",
          links: [],
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/keep.pdf" })],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.enterDraftThread());

      expect(h.draftThreadRef.current?.text).toBe("keep typing");
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([
        attachment({ path: "/keep.pdf" }),
      ]);
    });

    it("discards stashed draft and attachments when enterDraftThread(preferredCwd) specifies a workspace", () => {
      const h = makeHarness({
        workspaces: [{ path: "/w", exists: true }, { path: "/other", exists: true }],
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "old draft",
          links: [],
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/old.pdf" })],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.leaveDraftThread());
      act(() => result.current.enterDraftThread("/other"));

      expect(h.draftThreadRef.current?.cwd).toBe("/other");
      expect(h.draftThreadRef.current?.text).toBe("");
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([]);
    });

    it("falls back to an existing workspace if the stashed cwd no longer exists", () => {
      const h = makeHarness({
        workspaces: [
          { path: "/gone", exists: false },
          { path: "/alive", exists: true },
        ],
        initialDraft: {
          cwd: "/gone",
          mode: "yolo",
          modelRef: "m1",
          reasoningEffort: "low",
          text: "preserve me",
          links: [],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.leaveDraftThread());
      act(() => result.current.enterDraftThread());

      expect(h.draftThreadRef.current).toEqual({
        slot: LOCAL_SLOT,
        cwd: "/alive",
        mode: "yolo",
        modelRef: "m1",
        reasoningEffort: "low",
        text: "preserve me",
        links: [],
      });
    });

    it("clearDraftState also clears any stashed draft so next enterDraftThread starts empty", () => {
      const h = makeHarness({
        workspaces: [{ path: "/w", exists: true }],
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "to be cleared",
          links: [],
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/a.pdf" })],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.leaveDraftThread());
      act(() => result.current.clearDraftState());
      act(() => result.current.enterDraftThread());

      expect(h.draftThreadRef.current?.text).toBe("");
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([]);
    });
  });

  describe("persistNewThreadDefaults", () => {
    it("forwards the patch to the remembered defaults for the active slot", () => {
      const h = makeHarness({ slot: "remote-a" });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.persistNewThreadDefaults({ mode: "yolo", cwd: "/p" }));

      expect(readDefaults("remote-a")).toMatchObject({ mode: "yolo", cwd: "/p" });
      expect(localStorage.getItem(DEFAULTS_KEY(LOCAL_SLOT))).toBeNull();
    });
  });

  describe("browseDraftWorkspace", () => {
    it("returns early when the picker is cancelled (null)", async () => {
      const h = makeHarness({
        initialDraft: {
          cwd: "/old",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "",
          links: [],
        },
      });
      h.ensureDraftCwd.mockResolvedValueOnce(null);
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.browseDraftWorkspace());
      await flush();

      expect(h.ensureDraftCwd).toHaveBeenCalledTimes(1);
      expect(h.draftThreadRef.current?.cwd).toBe("/old");
      expect(readDefaults()).toBeNull();
    });

    it("selects the picked workspace when the picker returns a path", async () => {
      const h = makeHarness({
        initialDraft: {
          cwd: "/old",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "",
          links: [],
        },
      });
      h.ensureDraftCwd.mockResolvedValueOnce("/picked");
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.browseDraftWorkspace());
      await flush();

      expect(h.draftThreadRef.current?.cwd).toBe("/picked");
      expect(readDefaults()).toMatchObject({ cwd: "/picked" });
    });
  });

  describe("selectDraftWorkspace", () => {
    it("updates the draft cwd and remembers it", () => {
      const h = makeHarness({
        initialDraft: {
          cwd: "/old",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "",
          links: [],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.selectDraftWorkspace("/chosen"));

      expect(h.draftThreadRef.current?.cwd).toBe("/chosen");
      expect(readDefaults()).toMatchObject({ cwd: "/chosen" });
    });
  });

  describe("adoptBrowsedWorkspace", () => {
    it("fills cwd on an active workspace-less draft while preserving text, links, options, attachments and quotes", () => {
      const sampleQuote: PendingQuote = {
        id: "q1",
        itemId: "i1",
        text: "quoted snippet",
        textOffset: 0,
      };
      const sampleLink = {
        id: "l1",
        start: 0,
        end: 5,
        label: "docs",
        url: "https://example.com/docs",
      };
      const h = makeHarness({
        workspaces: [{ path: "/picked", exists: true }],
        initialDraft: {
          cwd: null,
          mode: "yolo",
          modelRef: "model-b",
          reasoningEffort: "high",
          text: "@docs very long first-time instruction",
          links: [sampleLink],
          persistentMode: true,
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/spec.pdf" })],
        },
        initialPendingQuotes: {
          [DRAFT_ATTACHMENT_KEY]: [sampleQuote],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.adoptBrowsedWorkspace("/picked"));

      expect(h.draftThreadRef.current).toEqual({
        slot: LOCAL_SLOT,
        cwd: "/picked",
        mode: "yolo",
        modelRef: "model-b",
        reasoningEffort: "high",
        text: "@docs very long first-time instruction",
        links: [sampleLink],
        persistentMode: true,
      });
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([
        attachment({ path: "/spec.pdf" }),
      ]);
      expect(h.pendingQuotes.current[DRAFT_ATTACHMENT_KEY]).toEqual([sampleQuote]);
      expect(h.setDraftError).toHaveBeenLastCalledWith(null);
      expect(readDefaults(LOCAL_SLOT).cwd).toBe("/picked");
    });

    it("switches cwd on an active draft that already has a workspace without clearing its content", () => {
      const h = makeHarness({
        workspaces: [
          { path: "/old", exists: true },
          { path: "/new", exists: true },
        ],
        initialDraft: {
          cwd: "/old",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "keep my prompt",
          links: [],
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/a.pdf" })],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.adoptBrowsedWorkspace("/new"));

      expect(h.draftThreadRef.current?.cwd).toBe("/new");
      expect(h.draftThreadRef.current?.text).toBe("keep my prompt");
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([
        attachment({ path: "/a.pdf" }),
      ]);
      expect(readDefaults(LOCAL_SLOT).cwd).toBe("/new");
    });

    it("restores a stashed workspace-less draft and binds the browsed cwd", () => {
      const h = makeHarness({
        workspaces: [{ path: "/picked", exists: true }],
        initialDraft: {
          cwd: null,
          mode: "yolo",
          modelRef: "m1",
          reasoningEffort: "low",
          text: "stashed without cwd",
          links: [],
          persistentMode: true,
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/stash.pdf" })],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.leaveDraftThread());
      expect(h.draftThreadRef.current).toBeNull();

      act(() => result.current.adoptBrowsedWorkspace("/picked"));

      expect(h.draftThreadRef.current).toEqual({
        slot: LOCAL_SLOT,
        cwd: "/picked",
        mode: "yolo",
        modelRef: "m1",
        reasoningEffort: "low",
        text: "stashed without cwd",
        links: [],
        persistentMode: true,
      });
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([
        attachment({ path: "/stash.pdf" }),
      ]);
      expect(readDefaults(LOCAL_SLOT).cwd).toBe("/picked");
    });

    it("does not carry a stashed draft bound to another workspace into a newly browsed workspace", () => {
      const h = makeHarness({
        workspaces: [
          { path: "/w", exists: true },
          { path: "/other", exists: true },
        ],
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "belongs to /w",
          links: [],
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/w.pdf" })],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.leaveDraftThread());
      act(() => result.current.adoptBrowsedWorkspace("/other"));

      expect(h.draftThreadRef.current?.cwd).toBe("/other");
      expect(h.draftThreadRef.current?.text).toBe("");
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([]);
      expect(readDefaults(LOCAL_SLOT).cwd).toBe("/other");
    });

    it("opens a fresh draft and remembers cwd when no active or stashed draft exists", () => {
      const h = makeHarness({
        workspaces: [{ path: "/picked", exists: true }],
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.adoptBrowsedWorkspace("/picked"));

      expect(h.draftThreadRef.current).toMatchObject({
        cwd: "/picked",
        text: "",
        links: [],
      });
      expect(readDefaults(LOCAL_SLOT).cwd).toBe("/picked");
    });
  });
});

describe("useDraftThreadLifecycle remote slots", () => {
  it("enterDraftThread(slot) carries slot, aligns active slot and uses that slot's defaults/workspaces", () => {
    localStorage.setItem(
      DEFAULTS_KEY("remote-a"),
      JSON.stringify({ cwd: "/srv/a", mode: "yolo" }),
    );
    const h = makeHarness({
      slot: LOCAL_SLOT,
      workspacesBySlot: {
        "remote-a": [{ path: "/srv/a", exists: true }],
      },
    });
    const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

    act(() => result.current.enterDraftThread(undefined, "remote-a"));

    expect(h.focusSlot).toHaveBeenCalledWith("remote-a");
    expect(h.deps.activeSlotRef.current).toBe("remote-a");
    expect(h.ensureSlotConnected).toHaveBeenCalledWith("remote-a");
    expect(h.draftThreadRef.current).toMatchObject({
      slot: "remote-a",
      cwd: "/srv/a",
      mode: "yolo",
    });
  });

  it("changeDraftWorkspace(cwd, slot) updates draft slot and remembers defaults on that slot", () => {
    const h = makeHarness({
      initialDraft: {
        slot: LOCAL_SLOT,
        cwd: "/old",
        mode: "normal",
        modelRef: null,
        reasoningEffort: null,
        text: "keep",
        links: [],
      },
    });
    const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

    act(() => result.current.changeDraftWorkspace("/srv/new", "remote-a"));

    expect(h.focusSlot).toHaveBeenCalledWith("remote-a");
    expect(h.draftThreadRef.current).toMatchObject({
      slot: "remote-a",
      cwd: "/srv/new",
      text: "keep",
    });
    expect(readDefaults("remote-a")).toMatchObject({ cwd: "/srv/new" });
    expect(readDefaults(LOCAL_SLOT)).toBeNull();
  });

  it("adoptBrowsedWorkspace(cwd, slot) switches an existing draft to the remote slot", () => {
    const h = makeHarness({
      initialDraft: {
        slot: LOCAL_SLOT,
        cwd: "/old",
        mode: "normal",
        modelRef: null,
        reasoningEffort: null,
        text: "hello",
        links: [],
      },
    });
    const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

    act(() => result.current.adoptBrowsedWorkspace("/srv/picked", "remote-a"));

    expect(h.focusSlot).toHaveBeenCalledWith("remote-a");
    expect(h.draftThreadRef.current).toMatchObject({
      slot: "remote-a",
      cwd: "/srv/picked",
      text: "hello",
    });
    expect(readDefaults("remote-a")).toMatchObject({ cwd: "/srv/picked" });
  });
});

describe("useDraftThreadLifecycle remote slot routing fixes", () => {
  it("browseDraftWorkspace always browses the local folder picker and returns the draft to local", async () => {
    const h = makeHarness({
      slot: "remote-a",
      workspaces: [{ path: "/local-proj", exists: true }],
      initialDraft: {
        slot: "remote-a",
        cwd: "/srv/old",
        mode: "normal",
        modelRef: null,
        reasoningEffort: null,
        text: "keep me",
        links: [],
      },
    });
    h.ensureDraftCwd.mockResolvedValueOnce("/local/picked");
    const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

    act(() => result.current.browseDraftWorkspace());
    await flush();

    expect(h.ensureDraftCwd).toHaveBeenCalledWith(LOCAL_SLOT);
    expect(h.focusSlot).toHaveBeenCalledWith(LOCAL_SLOT);
    expect(h.draftThreadRef.current).toMatchObject({
      slot: LOCAL_SLOT,
      cwd: "/local/picked",
      text: "keep me",
    });
    expect(readDefaults(LOCAL_SLOT)).toMatchObject({ cwd: "/local/picked" });
    expect(readDefaults("remote-a")).toBeNull();
  });

  it("enterDraftThread without slot does not reuse a draft belonging to another slot", () => {
    const h = makeHarness({
      slot: LOCAL_SLOT,
      workspaces: [{ path: "/local", exists: true }],
      initialDraft: {
        slot: "remote-a",
        cwd: "/srv/old",
        mode: "normal",
        modelRef: null,
        reasoningEffort: null,
        text: "remote text",
        links: [],
      },
    });
    const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

    act(() => result.current.enterDraftThread());

    expect(h.draftThreadRef.current).toMatchObject({
      slot: LOCAL_SLOT,
      cwd: "/local",
      text: "",
    });
  });
});
