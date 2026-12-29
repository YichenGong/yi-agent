import { describe, expect, it, vi } from "vitest";
import {
  buildContextAnchor,
  buildSendInputParams,
  createOptimisticSendState,
  PREPARING_NOTICE_DELAY_MS,
  PREPARING_WAIT_TIMEOUT_MS,
  pendingQuotesToWire,
  reconcileDraftModelAndEffort,
  rollbackOptimisticSend,
  selectSendMethod,
  validateSendGates,
  waitForPendingActivation,
} from "./composerSendHelpers";
import type { PendingAttachment } from "./attachmentLimits";
import type { DraftInlineLink } from "./inlineLinks";
import type { ModelList } from "./models";
import type { PendingQuote } from "./textQuoteAnchor";
import type { ThreadStore, ThreadView } from "./threadStore";

describe("reconcileDraftModelAndEffort", () => {
  const catalog: ModelList = {
    models: [
      { name: "m-a", reasoning_capabilities: null } as never,
      { name: "m-b", reasoning_capabilities: null } as never,
    ],
    default_model: "m-a",
    subagent_model: null,
    effective: null,
  };

  it("keeps a remembered modelRef that exists in the catalog", () => {
    expect(
      reconcileDraftModelAndEffort({
        catalog,
        modelRef: "m-b",
        reasoningEffort: null,
      }),
    ).toEqual({ modelRef: "m-b", reasoningEffort: null });
  });

  it("drops a modelRef missing from the catalog to null", () => {
    expect(
      reconcileDraftModelAndEffort({
        catalog,
        modelRef: "m-gone",
        reasoningEffort: null,
      }),
    ).toEqual({ modelRef: null, reasoningEffort: null });
  });

  it("drops an unsupported effort for the resolved model", () => {
    const withCap: ModelList = {
      ...catalog,
      models: [
        {
          name: "m-a",
          provider: "openai",
          api_style: "chat",
          reasoning_capabilities: {
            chat: { supported: ["low", "high"], probed_at: 1 },
          },
        } as never,
      ],
      default_model: "m-a",
    };
    expect(
      reconcileDraftModelAndEffort({
        catalog: withCap,
        modelRef: "m-a",
        reasoningEffort: "xhigh",
      }),
    ).toEqual({ modelRef: "m-a", reasoningEffort: null });
    expect(
      reconcileDraftModelAndEffort({
        catalog: withCap,
        modelRef: "m-a",
        reasoningEffort: "high",
      }),
    ).toEqual({ modelRef: "m-a", reasoningEffort: "high" });
  });

  it("keeps both values when the catalog could not be read", () => {
    expect(
      reconcileDraftModelAndEffort({
        catalog: null,
        modelRef: "m-gone",
        reasoningEffort: "xhigh",
      }),
    ).toEqual({ modelRef: "m-gone", reasoningEffort: "xhigh" });
  });
});

describe("validateSendGates", () => {
  const base = {
    offline: false,
    connecting: false,
    remote: false,
    listSynced: true,
  };

  it("rejects when offline or connecting", () => {
    expect(validateSendGates({ ...base, offline: true })).toBe("connecting");
    expect(validateSendGates({ ...base, connecting: true })).toBe("connecting");
  });

  it("rejects remote sends before the list is synced, but allows desktop", () => {
    expect(
      validateSendGates({ ...base, remote: true, listSynced: false }),
    ).toBe("syncing");
    expect(
      validateSendGates({ ...base, remote: false, listSynced: false }),
    ).toBeNull();
  });

  it("rejects failed/syncing content states distinctly", () => {
    expect(validateSendGates({ ...base, syncState: "failed" })).toBe(
      "content_not_loaded",
    );
    expect(validateSendGates({ ...base, syncState: "syncing" })).toBe("syncing");
    expect(validateSendGates({ ...base, syncState: "synced" })).toBeNull();
  });

  it("rejects attachments during a running turn (interject would drop them)", () => {
    expect(
      validateSendGates({ ...base, hasAttachments: true, busyWithTurn: true }),
    ).toBe("attachment_blocked");
    expect(
      validateSendGates({ ...base, hasAttachments: true, busyWithTurn: false }),
    ).toBeNull();
    expect(
      validateSendGates({ ...base, hasAttachments: false, busyWithTurn: true }),
    ).toBeNull();
  });
});

describe("pendingQuotesToWire", () => {
  it("drops textOffset and omits blank comments", () => {
    const q: PendingQuote = {
      id: "q1",
      itemId: "i1",
      text: "hello",
      comment: "   ",
      prefix: "pre",
      suffix: "suf",
      textOffset: 12,
    };
    expect(pendingQuotesToWire([q])).toEqual([
      { id: "q1", itemId: "i1", text: "hello", prefix: "pre", suffix: "suf" },
    ]);
  });

  it("keeps a non-blank comment", () => {
    expect(
      pendingQuotesToWire([
        { id: "q2", itemId: "i2", text: "t", comment: "note", textOffset: 0 },
      ]),
    ).toEqual([{ id: "q2", itemId: "i2", text: "t", comment: "note" }]);
  });
});

describe("buildSendInputParams", () => {
  const image = (over: Partial<PendingAttachment> = {}): PendingAttachment => ({
    path: "/tmp/a.png",
    name: "a.png",
    size: 3,
    kind: "image",
    ...over,
  });
  const doc: PendingAttachment = {
    path: "/tmp/b.pdf",
    name: "b.pdf",
    size: 9,
    kind: "document",
  };

  it("puts attachments before the text block and preserves the baseline text shape", () => {
    const params = buildSendInputParams({
      threadId: "t1",
      text: "hi",
      images: [],
      documents: [],
      wireQuotes: [],
      wireLinks: [],
    });
    expect(params).toEqual({
      threadId: "t1",
      input: [{ type: "text", text: "hi" }],
    });
  });

  it("maps remote images by uploadId and desktop images by path", () => {
    const params = buildSendInputParams({
      threadId: "t1",
      text: "look",
      images: [image({ uploadId: "u1" }), image({ path: "/local.png" })],
      documents: [doc],
      wireQuotes: [],
      wireLinks: [],
    });
    expect(params.input).toEqual([
      { type: "uploaded_image", uploadId: "u1" },
      { type: "image", path: "/local.png" },
      { type: "attachment", path: "/tmp/b.pdf" },
      { type: "text", text: "look" },
    ]);
  });

  it("includes links only when present, and keeps quote comments/anchors", () => {
    const params = buildSendInputParams({
      threadId: "t1",
      text: "see @doc",
      images: [],
      documents: [],
      wireQuotes: [{ id: "q1", itemId: "i1", text: "hi", comment: "c" }],
      wireLinks: [{ start: 4, end: 8, url: "https://x/y" }],
    });
    expect(params.input).toEqual([
      { type: "quote", id: "q1", itemId: "i1", text: "hi", comment: "c" },
      {
        type: "text",
        text: "see @doc",
        links: [{ start: 4, end: 8, url: "https://x/y" }],
      },
    ]);
  });

  it("allows a pure-attachment message with empty text", () => {
    const params = buildSendInputParams({
      threadId: "t1",
      text: "",
      images: [],
      documents: [doc],
      wireQuotes: [],
      wireLinks: [],
    });
    expect(params.input).toEqual([
      { type: "attachment", path: "/tmp/b.pdf" },
      { type: "text", text: "" },
    ]);
  });
});

describe("selectSendMethod", () => {
  it("never switches to turn/interject when attachments or quotes are present", () => {
    expect(selectSendMethod({ hasFiles: true, busyWithTurn: true })).toBe(
      "turn/start",
    );
  });

  it("uses turn/interject for plain text on a busy thread", () => {
    expect(selectSendMethod({ hasFiles: false, busyWithTurn: true })).toBe(
      "turn/interject",
    );
    expect(selectSendMethod({ hasFiles: false, busyWithTurn: false })).toBe(
      "turn/start",
    );
  });
});

describe("buildContextAnchor", () => {
  const params = { threadId: "t1", input: [{ type: "text" as const, text: "x" }] };

  it("attaches the anchor only for remote turn/start with a known epoch", () => {
    expect(
      buildContextAnchor({
        remote: true,
        contentEpoch: 3,
        lastServerItemId: "i9",
        method: "turn/start",
        params,
      }),
    ).toEqual({
      ...params,
      contextAnchor: { contentEpoch: 3, lastItemId: "i9" },
    });
  });

  it("omits the anchor on desktop, interject, or unknown epoch", () => {
    expect(
      buildContextAnchor({
        remote: false,
        contentEpoch: 3,
        lastServerItemId: "i9",
        method: "turn/start",
        params,
      }),
    ).toBe(params);
    expect(
      buildContextAnchor({
        remote: true,
        contentEpoch: 3,
        lastServerItemId: "i9",
        method: "turn/interject",
        params,
      }),
    ).toBe(params);
    expect(
      buildContextAnchor({
        remote: true,
        contentEpoch: null,
        lastServerItemId: "i9",
        method: "turn/start",
        params,
      }),
    ).toBe(params);
  });
});

describe("createOptimisticSendState", () => {
  const base = {
    currentDraft: "hello",
    submittedText: "hello",
    attachmentsOverridden: false,
    fileCount: 0,
    quoteCount: 0,
    restoreDraftOnFailure: false,
  };

  it("clears the draft only when it still equals the submitted text", () => {
    expect(createOptimisticSendState(base).optimisticClearDraft).toBe(true);
    expect(
      createOptimisticSendState({ ...base, currentDraft: "other" })
        .optimisticClearDraft,
    ).toBe(false);
  });

  it("restores draft when restoreDraftOnFailure is set even without clearing", () => {
    const s = createOptimisticSendState({
      ...base,
      currentDraft: "other",
      restoreDraftOnFailure: true,
    });
    expect(s.shouldRestoreDraft).toBe(true);
  });

  it("clears pending only for non-overridden attachment lists", () => {
    expect(
      createOptimisticSendState({ ...base, fileCount: 2 }).optimisticClearPending,
    ).toBe(true);
    expect(
      createOptimisticSendState({
        ...base,
        fileCount: 2,
        attachmentsOverridden: true,
      }).optimisticClearPending,
    ).toBe(false);
  });

  it("restores pending when draft restore was explicitly requested", () => {
    const s = createOptimisticSendState({
      ...base,
      fileCount: 1,
      attachmentsOverridden: true,
      restoreDraftOnFailure: true,
    });
    expect(s.optimisticClearPending).toBe(false);
    expect(s.shouldRestorePending).toBe(true);
  });

  it("flags optimistic quote clearing whenever quotes exist", () => {
    expect(
      createOptimisticSendState({ ...base, quoteCount: 1 }).optimisticClearQuotes,
    ).toBe(true);
    expect(createOptimisticSendState(base).optimisticClearQuotes).toBe(false);
  });
});

describe("rollbackOptimisticSend", () => {
  function makeStore(draft: string, draftLinks: DraftInlineLink[] = []) {
    const emits: string[] = [];
    const sess = { dropLocalUserMessage: vi.fn() };
    const view = {
      draft,
      draftLinks,
      session: sess,
    } as unknown as ThreadView;
    const store = {
      batch: (fn: () => void) => fn(),
      mutateSession: (_id: string, fn: (s: typeof sess) => void) => fn(sess),
      peek: () => view,
      setDraftState: vi.fn((_id: string, text: string, links: DraftInlineLink[]) => {
        view.draft = text;
        view.draftLinks = links;
        emits.push(text);
      }),
    } as unknown as ThreadStore;
    return { store, sess, view, emits };
  }

  it("drops the optimistic bubble and restores the draft when still empty", () => {
    const { store, sess, view } = makeStore("");
    const setPending = vi.fn();
    const setPendingQuotes = vi.fn();
    rollbackOptimisticSend({
      store,
      id: "t1",
      text: "hello",
      links: [],
      files: [],
      quotes: [],
      shouldRestoreDraft: true,
      shouldRestorePending: false,
      optimisticClearQuotes: false,
      setPending,
      setPendingQuotes,
    });
    expect(sess.dropLocalUserMessage).toHaveBeenCalledWith("hello");
    expect(view.draft).toBe("hello");
    expect(setPending).not.toHaveBeenCalled();
    expect(setPendingQuotes).not.toHaveBeenCalled();
  });

  it("does not overwrite a draft the user typed while the send was in flight", () => {
    const { store, view } = makeStore("typed later");
    rollbackOptimisticSend({
      store,
      id: "t1",
      text: "hello",
      links: [],
      files: [],
      quotes: [],
      shouldRestoreDraft: true,
      shouldRestorePending: false,
      optimisticClearQuotes: false,
      setPending: vi.fn(),
      setPendingQuotes: vi.fn(),
    });
    expect(view.draft).toBe("typed later");
  });

  it("does not overwrite a non-empty draftLinks list when restoring", () => {
    const newerLink: DraftInlineLink = {
      id: "l2",
      start: 0,
      end: 1,
      label: "n",
      url: "https://example.com/newer",
    };
    const { store, view } = makeStore("", [newerLink]);
    rollbackOptimisticSend({
      store,
      id: "t1",
      text: "hello",
      links: [{ id: "l1", start: 0, end: 1, label: "o", url: "https://example.com/old" }],
      files: [],
      quotes: [],
      shouldRestoreDraft: true,
      shouldRestorePending: false,
      optimisticClearQuotes: false,
      setPending: vi.fn(),
      setPendingQuotes: vi.fn(),
    });
    expect(view.draftLinks).toEqual([newerLink]);
    expect(view.draft).toBe("");
  });

  it("restores files and quotes only when those lists are still empty", () => {
    const { store } = makeStore("");
    const files = [
      { path: "/a", name: "a", size: 1, kind: "image" as const },
    ];
    const quotes = [{ id: "q", itemId: "i", text: "t", textOffset: 0 }];
    const setPending = vi.fn(
      (updater: (p: Record<string, PendingAttachment[]>) => Record<string, PendingAttachment[]>) =>
        updater({ t1: [] }),
    );
    const setPendingQuotes = vi.fn(
      (updater: (p: Record<string, PendingQuote[]>) => Record<string, PendingQuote[]>) =>
        updater({ t1: [] }),
    );
    rollbackOptimisticSend({
      store,
      id: "t1",
      text: "hello",
      links: [],
      files,
      quotes,
      shouldRestoreDraft: false,
      shouldRestorePending: true,
      optimisticClearQuotes: true,
      setPending,
      setPendingQuotes,
    });
    expect(setPending).toHaveBeenCalled();
    expect(setPendingQuotes).toHaveBeenCalled();

    // non-empty: keep the user's newer additions (identity preserved)
    const newerFiles: PendingAttachment[] = [
      { path: "/tmp/newer.txt", name: "newer.txt", size: 1, kind: "document" },
    ];
    const prevPending = { t1: newerFiles };
    const setPending2 = vi.fn(
      (updater: (p: Record<string, PendingAttachment[]>) => Record<string, PendingAttachment[]>) =>
        updater(prevPending),
    );
    const prevQuotes = { t1: quotes };
    const setPendingQuotes2 = vi.fn(
      (updater: (p: Record<string, PendingQuote[]>) => Record<string, PendingQuote[]>) =>
        updater(prevQuotes),
    );
    rollbackOptimisticSend({
      store,
      id: "t1",
      text: "hello",
      links: [],
      files,
      quotes,
      shouldRestoreDraft: false,
      shouldRestorePending: true,
      optimisticClearQuotes: true,
      setPending: setPending2,
      setPendingQuotes: setPendingQuotes2,
    });
    expect(setPending2.mock.results[0]?.value).toBe(prevPending);
    expect(setPendingQuotes2.mock.results[0]?.value).toBe(prevQuotes);
  });
});

describe("waitForPendingActivation", () => {
  function fakeTimers() {
    let seq = 0;
    const timers = new Map<number, { fn: () => void; ms: number }>();
    return {
      setTimer: (fn: () => void, ms: number) => {
        const h = ++seq;
        timers.set(h, { fn, ms });
        return h as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimer: (h: ReturnType<typeof setTimeout>) => {
        timers.delete(h as unknown as number);
      },
      timers,
      fire: (h: number) => {
        const t = timers.get(h);
        if (t) {
          timers.delete(h);
          t.fn();
        }
      },
    };
  }

  it("uses the 400ms notice delay and clears the wait timer when activation wins", async () => {
    const t = fakeTimers();
    let resolve!: (ok: boolean) => void;
    const activation = new Promise<boolean>((r) => {
      resolve = r;
    });
    let pending = true;
    const onNotice = vi.fn(() => true);
    const onClearNotice = vi.fn();
    const p = waitForPendingActivation({
      activation,
      isStillWaiting: () => true,
      hasPending: () => pending,
      onNotice,
      onClearNotice,
      setTimer: t.setTimer,
      clearTimer: t.clearTimer as (h: unknown) => void,
    });
    expect([...t.timers.values()][0]?.ms).toBe(PREPARING_NOTICE_DELAY_MS);
    pending = false;
    resolve(true);
    await expect(p).resolves.toEqual({ kind: "ready" });
    expect(onNotice).not.toHaveBeenCalled();
    expect(t.timers.size).toBe(0);
  });

  it("shows the notice after the delay and clears it once activation resolves", async () => {
    const t = fakeTimers();
    let resolve!: (ok: boolean) => void;
    const activation = new Promise<boolean>((r) => {
      resolve = r;
    });
    let pending = true;
    const onClearNotice = vi.fn();
    const p = waitForPendingActivation({
      activation,
      isStillWaiting: () => true,
      hasPending: () => pending,
      onNotice: () => true,
      onClearNotice,
      setTimer: t.setTimer,
      clearTimer: t.clearTimer as (h: unknown) => void,
    });
    const noticeHandle = [...t.timers.keys()][0]!;
    t.fire(noticeHandle);
    pending = false;
    resolve(true);
    await expect(p).resolves.toEqual({ kind: "ready" });
    expect(onClearNotice).toHaveBeenCalled();
  });

  it("reports a timeout with whether the notice was shown", async () => {
    const t = fakeTimers();
    const activation = new Promise<boolean>(() => {});
    const p = waitForPendingActivation({
      activation,
      isStillWaiting: () => true,
      hasPending: () => true,
      onNotice: () => true,
      onClearNotice: vi.fn(),
      setTimer: t.setTimer,
      clearTimer: t.clearTimer as (h: unknown) => void,
    });
    await Promise.resolve();
    const timers = [...t.timers.entries()];
    expect(timers[0]?.[1].ms).toBe(PREPARING_NOTICE_DELAY_MS);
    expect(timers[1]?.[1].ms).toBe(PREPARING_WAIT_TIMEOUT_MS);
    t.fire(timers[1]![0]);
    await expect(p).resolves.toEqual({ kind: "timeout", noticeShown: false });
  });

  it("reports noticeShown=true when the timeout fires after the notice", async () => {
    const t = fakeTimers();
    const activation = new Promise<boolean>(() => {});
    const p = waitForPendingActivation({
      activation,
      isStillWaiting: () => true,
      hasPending: () => true,
      onNotice: () => true,
      onClearNotice: vi.fn(),
      setTimer: t.setTimer,
      clearTimer: t.clearTimer as (h: unknown) => void,
    });
    await Promise.resolve();
    const handles = [...t.timers.keys()];
    t.fire(handles[0]!);
    t.fire(handles[1]!);
    await expect(p).resolves.toEqual({ kind: "timeout", noticeShown: true });
  });

  it("reports rejection and abandonment distinctly", async () => {
    const t1 = fakeTimers();
    await expect(
      waitForPendingActivation({
        activation: Promise.resolve(false),
        isStillWaiting: () => true,
        hasPending: () => false,
        onNotice: () => true,
        onClearNotice: vi.fn(),
        setTimer: t1.setTimer,
        clearTimer: t1.clearTimer as (h: unknown) => void,
      }),
    ).resolves.toEqual({ kind: "rejected" });

    const t2 = fakeTimers();
    await expect(
      waitForPendingActivation({
        activation: Promise.resolve(true),
        isStillWaiting: () => false,
        hasPending: () => false,
        onNotice: () => true,
        onClearNotice: vi.fn(),
        setTimer: t2.setTimer,
        clearTimer: t2.clearTimer as (h: unknown) => void,
      }),
    ).resolves.toEqual({ kind: "abandoned" });

    const t3 = fakeTimers();
    await expect(
      waitForPendingActivation({
        activation: Promise.resolve(true),
        isStillWaiting: () => true,
        hasPending: () => true,
        onNotice: () => true,
        onClearNotice: vi.fn(),
        setTimer: t3.setTimer,
        clearTimer: t3.clearTimer as (h: unknown) => void,
      }),
    ).resolves.toEqual({ kind: "abandoned" });
  });
});
