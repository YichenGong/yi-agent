# Drag-to-Attachment & Attachment Card UI Redesign Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Automatically convert whitelisted dropped documents and images into pending attachments while keeping non-whitelisted files/directories as inserted draft paths, and redesign the composer attachment chips into rounded cards with type-colored badges and a layered floating close button.

**Architecture:** Add a pure drop-classification helper (`classifyDroppedPaths`) in `desktop/src/lib/attachmentLimits.ts`, unify deduplicated pending-attachment enqueueing inside `useComposerActions.ts` for both file-picker and drag-and-drop paths in `App.tsx`, and restyle `AttachmentChips.tsx` + `AttachmentThumb.tsx` with dual-theme semantic hex tokens in `desktop/src/index.css` guarded by `themeContrast.test.ts`.

**Tech Stack:** TypeScript, React 19, Tailwind CSS v4 (`@theme inline`), Vitest, React Testing Library, headless Chrome UI screenshot harness (`ui-screenshot`).

## Global Constraints

- Design spec: `docs/superpowers/specs/2026-12-24-drag-attachment-card-design.md`
- Left paperclip attach button in `MessageInput.tsx` MUST remain unchanged (`rounded-lg`, `h-7`, `w-7`, no `border-line-strong`, `title="附加文件"`, `aria-hidden="true"` SVG).
- Backend `attachments.rs`, `read_document`, and `ATTACHMENT_EXTENSIONS` / `IMAGE_EXTENSIONS` whitelists MUST NOT change.
- Sent user message bubble attachments in `ChatView.tsx` MUST NOT change.
- All new CSS color tokens in `desktop/src/index.css` MUST be declared in both `:root` and `[data-theme="light"]` using 6-digit lowercase hex (`#rrggbb`) and MUST NOT disturb locked tokens (`--accent-soft`, `--accent-soft-border`, `--line-strong`).
- Preserve all existing test contracts in `AttachmentChips.test.tsx`, `MessageInput.test.tsx`, `useDragDropPaths.test.ts`, `App.test.tsx`, and `themeContrast.test.ts`.
- Run `npm test` (under `desktop/`) and `just ci` (under `yi-agent-rs/`) before final handoff, and visually verify light/dark themes using `ui-screenshot` skill.

---

### Task 1: Pure Drop Classification Helper (`classifyDroppedPaths`)

**Files:**
- Modify: `desktop/src/lib/attachmentLimits.ts:109-119`
- Test: `desktop/src/lib/attachmentLimits.test.ts:53-68`

**Interfaces:**
- Consumes: `ATTACHMENT_EXTENSIONS`, `IMAGE_EXTENSIONS`, `fileNameOf`, `extensionOf`, `PendingAttachment` in `desktop/src/lib/attachmentLimits.ts`
- Produces:
  ```ts
  export interface ClassifiedDrop {
    attachments: PendingAttachment[];
    textPaths: string[];
  }
  export function classifyDroppedPaths(paths: readonly string[]): ClassifiedDrop
  ```

- [ ] **Step 1: Write the failing tests in `desktop/src/lib/attachmentLimits.test.ts`**

Append to `desktop/src/lib/attachmentLimits.test.ts` (and add `classifyDroppedPaths` to the import from `./attachmentLimits`):

```ts
describe("classifyDroppedPaths", () => {
  it("routes whitelisted documents and images to attachments and others to textPaths", () => {
    const res = classifyDroppedPaths([
      "/tmp/10_ES_2021.PDF",
      "/tmp/photo.png",
      "/Users/me/My Docs",
      "/repo/src/main.rs",
      "/tmp/notes.md",
      "/tmp/diagram.WEBP",
    ]);

    expect(res.attachments).toEqual([
      { path: "/tmp/10_ES_2021.PDF", name: "10_ES_2021.PDF", size: 0, kind: "document" },
      { path: "/tmp/photo.png", name: "photo.png", size: 0, kind: "image" },
      { path: "/tmp/notes.md", name: "notes.md", size: 0, kind: "document" },
      { path: "/tmp/diagram.WEBP", name: "diagram.WEBP", size: 0, kind: "image" },
    ]);
    expect(res.textPaths).toEqual(["/Users/me/My Docs", "/repo/src/main.rs"]);
  });

  it("deduplicates identical attachment paths within a single drop while keeping order", () => {
    const res = classifyDroppedPaths([
      "/tmp/a.pdf",
      "/tmp/a.pdf",
      "/tmp/b.jpg",
      "/tmp/b.jpg",
    ]);
    expect(res.attachments).toEqual([
      { path: "/tmp/a.pdf", name: "a.pdf", size: 0, kind: "document" },
      { path: "/tmp/b.jpg", name: "b.jpg", size: 0, kind: "image" },
    ]);
    expect(res.textPaths).toEqual([]);
  });

  it("handles empty input", () => {
    expect(classifyDroppedPaths([])).toEqual({ attachments: [], textPaths: [] });
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/attachmentLimits.test.ts`
Expected: FAIL with `classifyDroppedPaths is not a function` or import error.

- [ ] **Step 3: Implement `classifyDroppedPaths` in `desktop/src/lib/attachmentLimits.ts`**

Append after `pendingKindFromPath` in `desktop/src/lib/attachmentLimits.ts`:

```ts
export interface ClassifiedDrop {
  attachments: PendingAttachment[];
  textPaths: string[];
}

/**
 * 把拖入输入框的本地路径分流为「可作为附件发送的文件」与「保留插入草稿的路径」。
 *
 * 白名单内的图片与文档直接入待发附件列表；目录、无扩展名路径、以及代码等非白名单
 * 文件保持原有行为，按纯文本路径插进光标处。单次拖入内相同的附件路径自动去重。
 */
export function classifyDroppedPaths(paths: readonly string[]): ClassifiedDrop {
  const attachments: PendingAttachment[] = [];
  const textPaths: string[] = [];
  const seenAttachmentPaths = new Set<string>();

  for (const path of paths) {
    const ext = extensionOf(path);
    const isImage = (IMAGE_EXTENSIONS as readonly string[]).includes(ext);
    const isDocument = !isImage && (ATTACHMENT_EXTENSIONS as readonly string[]).includes(ext);
    if (isImage || isDocument) {
      if (seenAttachmentPaths.has(path)) continue;
      seenAttachmentPaths.add(path);
      attachments.push({
        path,
        name: fileNameOf(path),
        size: 0,
        kind: isImage ? "image" : "document",
      });
    } else {
      textPaths.push(path);
    }
  }

  return { attachments, textPaths };
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/attachmentLimits.test.ts`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/attachmentLimits.ts desktop/src/lib/attachmentLimits.test.ts
git commit -m "feat(desktop): add classifyDroppedPaths for drag-to-attachment routing"
```

---

### Task 2: Deduplicated Enqueue in `useComposerActions` & Drag Wiring in `App.tsx`

**Files:**
- Modify: `desktop/src/hooks/useComposerActions.ts:143-163,884-893,973-1015`
- Modify: `desktop/src/App.tsx:120-135,2095-2105,2535-2561`
- Test: `desktop/src/App.test.tsx:7445-7503`

**Interfaces:**
- Consumes: `classifyDroppedPaths` from `../lib/attachmentLimits`
- Produces: `addPendingAttachments: (items: PendingAttachment[]) => void` on `ComposerActions` returned by `useComposerActions`

- [ ] **Step 1: Write the failing integration tests in `desktop/src/App.test.tsx`**

Inside `describe("拖入路径", ...)` in `desktop/src/App.test.tsx` (after the existing 3 tests around line 7502), add:

```tsx
  it("拖入白名单文档与图片时直接生成待发附件卡片而不改草稿", async () => {
    render(<App />);
    await waitFor(() => expect(screen.getByRole("textbox")).toBeTruthy());
    const card = screen.getByTestId("composer-card");
    stubRect(card, { left: 0, top: 0, right: 400, bottom: 120 });

    await act(async () => {
      dragDrop.fn?.({
        payload: {
          type: "drop",
          paths: ["/tmp/10_ES_2021.pdf", "/tmp/shot.png"],
          position: { x: 10, y: 10 },
        },
      });
    });

    const ta = screen.getByRole("textbox") as HTMLTextAreaElement;
    expect(ta.value).toBe("");
    const chips = screen.getByTestId("attachment-chips");
    expect(chips.textContent).toContain("10_ES_2021.pdf");
    expect(chips.textContent).toContain("shot.png");
  });

  it("混合拖入 PDF 与目录时：PDF 成附件卡片，目录路径插入草稿", async () => {
    render(<App />);
    await waitFor(() => expect(screen.getByRole("textbox")).toBeTruthy());
    const card = screen.getByTestId("composer-card");
    stubRect(card, { left: 0, top: 0, right: 400, bottom: 120 });

    await act(async () => {
      dragDrop.fn?.({
        payload: {
          type: "drop",
          paths: ["/tmp/report.pdf", "/Users/me/My Docs"],
          position: { x: 10, y: 10 },
        },
      });
    });

    const ta = screen.getByRole("textbox") as HTMLTextAreaElement;
    expect(ta.value).toBe('"/Users/me/My Docs"');
    const chips = screen.getByTestId("attachment-chips");
    expect(chips.textContent).toContain("report.pdf");
  });

  it("重复拖入同一文档时按 path 去重只保留一张卡片", async () => {
    render(<App />);
    await waitFor(() => expect(screen.getByRole("textbox")).toBeTruthy());
    const card = screen.getByTestId("composer-card");
    stubRect(card, { left: 0, top: 0, right: 400, bottom: 120 });

    await act(async () => {
      dragDrop.fn?.({
        payload: {
          type: "drop",
          paths: ["/tmp/report.pdf"],
          position: { x: 10, y: 10 },
        },
      });
    });
    await act(async () => {
      dragDrop.fn?.({
        payload: {
          type: "drop",
          paths: ["/tmp/report.pdf"],
          position: { x: 10, y: 10 },
        },
      });
    });

    expect(screen.getAllByRole("button", { name: "移除 report.pdf" })).toHaveLength(1);
  });
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "拖入路径"`
Expected: Existing 3 tests PASS, new 3 tests FAIL because dropped PDF/PNG paths are currently inserted into the textarea instead of `attachment-chips`.

- [ ] **Step 3: Add `addPendingAttachments` to `desktop/src/hooks/useComposerActions.ts`**

1. In `ComposerActions` interface (`desktop/src/hooks/useComposerActions.ts`), add:
   ```ts
   addPendingAttachments: (items: PendingAttachment[]) => void;
   ```
2. Add helper inside `useComposerActions`:
   ```ts
   /** 向指定会话追加待发附件，按 `path` 去重以防重复卡片与重复发送。 */
   const enqueuePendingAttachments = (id: string, items: PendingAttachment[]): void => {
     if (items.length === 0) return;
     setPending((prev) => {
       const existing = prev[id] ?? [];
       const seen = new Set(existing.map((a) => a.path));
       const unique = items.filter((item) => {
         if (seen.has(item.path)) return false;
         seen.add(item.path);
         return true;
       });
       if (unique.length === 0) return prev;
       return { ...prev, [id]: [...existing, ...unique] };
     });
   };

   /** 向当前会话追加待发附件（拖拽分流与选择器共用去重语义）。 */
   const addPendingAttachments = (items: PendingAttachment[]): void => {
     const id = store.currentId;
     if (!id) return;
     enqueuePendingAttachments(id, items);
   };
   ```
3. In `pickIntoSession`, replace the `if (accepted.length > 0) { setPending(...); }` block with `enqueuePendingAttachments(id, accepted);`.
4. Return `addPendingAttachments` from `useComposerActions`.

- [ ] **Step 4: Wire `classifyDroppedPaths` in `desktop/src/App.tsx`**

1. Import `classifyDroppedPaths` from `./lib/attachmentLimits`.
2. Destructure `addPendingAttachments` from `useComposerActions(...)`.
3. Update `dropPathsIntoDraft` (keep comment updated to describe smart routing):
   ```ts
   const dropPathsIntoDraft = (paths: string[]): void => {
     const id = store.currentId;
     if (!id) return;
     const { attachments, textPaths } = classifyDroppedPaths(paths);
     if (attachments.length > 0) {
       addPendingAttachments(attachments);
     }
     if (textPaths.length > 0) {
       const { text, caret } = insertDroppedPaths(
         store.view(id).draft,
         composerCaret.current,
         textPaths,
       );
       store.setDraft(id, text);
       composerCaret.current = caret;
       setCaretSeek({ seq: ++seekSeq.current, pos: caret });
     }
   };
   ```

- [ ] **Step 5: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "拖入路径"`
Expected: All 6 tests in `describe("拖入路径")` PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/hooks/useComposerActions.ts desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): route dropped documents and images into pending attachments"
```

---

### Task 3: Dual-Theme Badge Color Tokens & Contrast Guard

**Files:**
- Modify: `desktop/src/index.css:83-96,141-186`
- Test: `desktop/src/themeContrast.test.ts:117-141`

**Interfaces:**
- Produces Tailwind utility classes via `@theme inline`:
  - `bg-attach-badge-pdf` (`--attach-badge-pdf`)
  - `bg-attach-badge-doc` (`--attach-badge-doc`)
  - `bg-attach-badge-sheet` (`--attach-badge-sheet`)
  - `bg-attach-badge-web` (`--attach-badge-web`)
  - `bg-attach-badge-text` (`--attach-badge-text`)

- [ ] **Step 1: Write the failing contrast tests in `desktop/src/themeContrast.test.ts`**

Inside `describe("inference & composer pill semantic contrast", ...)` (or a new `describe("attachment badge contrast", ...)` block right after line 140 in `desktop/src/themeContrast.test.ts`), add:

```ts
describe("attachment badge contrast", () => {
  const BADGE_TOKENS = [
    "--attach-badge-pdf",
    "--attach-badge-doc",
    "--attach-badge-sheet",
    "--attach-badge-web",
    "--attach-badge-text",
  ];

  for (const theme of themes) {
    it(`${theme.name}: attachment badge tokens are 6-digit hex and keep white text legible (>= 3:1)`, () => {
      for (const token of BADGE_TOKENS) {
        const bg = theme.tokens[token];
        expect(bg, `${theme.name} missing ${token}`).toMatch(/^#[0-9a-f]{6}$/);
        // Bold uppercase 10px badge with white ink: enforce >= 3:1 minimum legibility
        // (PDF/DOC/SHEET/TEXT reach >= 4.5:1 in light mode).
        expect(
          contrast("#ffffff", bg),
          `${theme.name} #ffffff on ${token}=${bg}`,
        ).toBeGreaterThanOrEqual(3);
      }
    });
  }
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/themeContrast.test.ts`
Expected: FAIL with `dark missing --attach-badge-pdf`.

- [ ] **Step 3: Add dual-theme tokens to `desktop/src/index.css`**

1. Inside `:root` (dark theme, after `--stop-fg`):
   ```css
   /* 附件卡片文件类型徽标底色（白字前景） */
   --attach-badge-pdf: #c94141;
   --attach-badge-doc: #3b82f6;
   --attach-badge-sheet: #2ea043;
   --attach-badge-web: #d97706;
   --attach-badge-text: #64748b;
   ```
2. Inside `[data-theme="light"]` (after `--stop-fg`):
   ```css
   --attach-badge-pdf: #d94848;
   --attach-badge-doc: #2f6feb;
   --attach-badge-sheet: #1f883d;
   --attach-badge-web: #c26a19;
   --attach-badge-text: #5a6473;
   ```
3. Inside `@theme inline` (after `--color-stop-fg`):
   ```css
   --color-attach-badge-pdf: var(--attach-badge-pdf);
   --color-attach-badge-doc: var(--attach-badge-doc);
   --color-attach-badge-sheet: var(--attach-badge-sheet);
   --color-attach-badge-web: var(--attach-badge-web);
   --color-attach-badge-text: var(--attach-badge-text);
   ```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/themeContrast.test.ts`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/index.css desktop/src/themeContrast.test.ts
git commit -m "feat(desktop): add dual-theme attachment badge color tokens"
```

---

### Task 4: Redesign `AttachmentChips` & `AttachmentThumb` Card UI

**Files:**
- Modify: `desktop/src/components/AttachmentThumb.tsx:19-79`
- Modify: `desktop/src/components/AttachmentChips.tsx:1-99`
- Test: `desktop/src/components/AttachmentChips.test.tsx:44-238`

**Interfaces:**
- Consumes: `bg-attach-badge-{pdf,doc,sheet,web,text}` from `desktop/src/index.css`; `PendingAttachment` & `fileNameOf` from `../lib/attachmentLimits`
- Produces: Redesigned `AttachmentChips` & `AttachmentThumb` preserving all existing props and `data-testid` / `aria-label` contracts

- [ ] **Step 1: Write the failing tests in `desktop/src/components/AttachmentChips.test.tsx`**

Append tests to `describe("AttachmentChips", ...)` in `desktop/src/components/AttachmentChips.test.tsx`:

```tsx
  it("renders typed file badges for document extensions", () => {
    render(
      <AttachmentChips
        attachments={[
          { path: "/tmp/a.pdf", name: "a.pdf", size: 0, kind: "document" },
          { path: "/tmp/b.docx", name: "b.docx", size: 0, kind: "document" },
          { path: "/tmp/c.csv", name: "c.csv", size: 0, kind: "document" },
          { path: "/tmp/d.htm", name: "d.htm", size: 0, kind: "document" },
          { path: "/tmp/e.md", name: "e.md", size: 0, kind: "document" },
        ]}
        onRemove={() => {}}
        call={imageCall}
      />,
    );

    const badges = screen.getAllByTestId("attachment-badge");
    expect(badges.map((el) => el.textContent)).toEqual(["PDF", "DOCX", "CSV", "HTML", "MD"]);
    expect(badges[0].className).toContain("bg-attach-badge-pdf");
    expect(badges[1].className).toContain("bg-attach-badge-doc");
    expect(badges[2].className).toContain("bg-attach-badge-sheet");
    expect(badges[3].className).toContain("bg-attach-badge-web");
    expect(badges[4].className).toContain("bg-attach-badge-text");
  });

  it("renders rounded attachment cards with a layered floating close button", () => {
    render(
      <AttachmentChips
        attachments={[
          { path: "/tmp/report.pdf", name: "report.pdf", size: 0, kind: "document" },
        ]}
        onRemove={() => {}}
        call={imageCall}
      />,
    );

    const row = screen.getByTestId("attachment-chips");
    expect(row.className).toContain("border-b");

    const closeBtn = screen.getByRole("button", { name: "移除 report.pdf" });
    expect(closeBtn.className).toContain("rounded-full");
    expect(closeBtn.className).toContain("absolute");
    expect(closeBtn.className).toContain("shadow-sm");
    expect(closeBtn.querySelector("svg")).toBeTruthy();
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/AttachmentChips.test.tsx`
Expected: FAIL because `attachment-badge` does not exist yet and close button is a plain inline `×`.

- [ ] **Step 3: Update `desktop/src/components/AttachmentThumb.tsx`**

Resize `AttachmentThumb` from `h-10 w-10` to `h-6 w-6 rounded-md` so image cards align vertically with document badge cards, and render a subtle image placeholder SVG icon inside the pending/loading placeholder while preserving `data-testid="attachment-thumb"`, `data-testid="attachment-thumb-error"`, and `title`:

```tsx
const placeholderIcon = (
  <svg
    viewBox="0 0 16 16"
    fill="none"
    stroke="currentColor"
    strokeWidth={1.5}
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
    className="h-3.5 w-3.5 text-fg-subtle"
  >
    <rect x="2" y="3" width="12" height="10" rx="1.5" />
    <circle cx="5.5" cy="6.5" r="1" fill="currentColor" stroke="none" />
    <path d="m3.5 11.5 3-3 2.2 2.2 1.8-1.8 2 2.6" />
  </svg>
);
```

- Pending error state: `<span data-testid="attachment-thumb" title={t("app.attachmentPendingPreview")} className="flex h-6 w-6 shrink-0 items-center justify-center rounded-md border border-line bg-surface">{placeholderIcon}</span>`
- Real error state: `<span data-testid="attachment-thumb-error" title={t("app.attachmentImageReadFailed", { error })} className="flex h-6 w-6 shrink-0 items-center justify-center rounded-md border border-red-400/40 bg-red-500/10 text-[10px] text-red-300">×</span>`
- Loading state: `<span data-testid="attachment-thumb" className="flex h-6 w-6 shrink-0 items-center justify-center rounded-md border border-line bg-surface">{placeholderIcon}</span>`
- Loaded `<img>`: `className="h-6 w-6 shrink-0 rounded-md object-cover"`

- [ ] **Step 4: Redesign `desktop/src/components/AttachmentChips.tsx`**

Add a pure helper `documentBadgeSpec(label: string): { text: string; bgClass: string }`:

```tsx
function documentBadgeSpec(label: string): { text: string; bgClass: string } {
  const dot = label.lastIndexOf(".");
  const ext = dot < 0 ? "" : label.slice(dot + 1).toLowerCase();
  switch (ext) {
    case "pdf":
      return { text: "PDF", bgClass: "bg-attach-badge-pdf" };
    case "docx":
      return { text: "DOCX", bgClass: "bg-attach-badge-doc" };
    case "csv":
      return { text: "CSV", bgClass: "bg-attach-badge-sheet" };
    case "html":
    case "htm":
      return { text: "HTML", bgClass: "bg-attach-badge-web" };
    default:
      return {
        text: ext ? ext.slice(0, 4).toUpperCase() : "FILE",
        bgClass: "bg-attach-badge-text",
      };
  }
}
```

Render the container and cards:

```tsx
  return (
    <div
      className="flex flex-wrap gap-2.5 border-b border-line px-3.5 pb-2.5 pt-3"
      data-testid="attachment-chips"
    >
      {attachments.map((a) => {
        const label = a.name || fileNameOf(a.path);
        const badge = a.kind === "image" ? null : documentBadgeSpec(label);
        return (
          <span
            key={a.path}
            className="relative inline-flex items-center gap-2 rounded-xl border border-line bg-panel/70 px-2.5 py-1.5 text-xs text-fg shadow-xs"
          >
            {a.kind === "image" ? (
              <AttachmentThumb
                path={a.path}
                threadId={threadId}
                call={call}
                pending={pending}
              />
            ) : (
              <span
                data-testid="attachment-badge"
                aria-hidden="true"
                className={`inline-flex h-6 min-w-7 shrink-0 items-center justify-center rounded-md px-1.5 text-[10px] font-bold tracking-wide text-white ${badge!.bgClass}`}
              >
                {badge!.text}
              </span>
            )}
            <span className="max-w-[11rem] truncate font-medium text-fg" title={a.path}>
              {label}
            </span>
            {a.size > 0 ? (
              <span className="shrink-0 text-[11px] text-fg-subtle">{formatSize(a.size)}</span>
            ) : null}
            <button
              type="button"
              aria-label={t("input.removeAttachment", { name: label })}
              className="absolute -right-1.5 -top-1.5 flex h-5 w-5 items-center justify-center rounded-full border border-line-strong bg-surface text-fg-subtle shadow-sm transition-colors hover:border-fg-subtle hover:bg-raised hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
              onClick={() => onRemove(a.path)}
            >
              <svg
                viewBox="0 0 12 12"
                fill="none"
                stroke="currentColor"
                strokeWidth={1.75}
                strokeLinecap="round"
                aria-hidden="true"
                className="h-2.5 w-2.5"
              >
                <path d="M3 3l6 6M9 3l-6 6" />
              </svg>
            </button>
          </span>
        );
      })}
    </div>
  );
```

- [ ] **Step 5: Run component and contrast tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/AttachmentChips.test.tsx src/components/MessageInput.test.tsx src/themeContrast.test.ts`
Expected: PASS

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/AttachmentThumb.tsx desktop/src/components/AttachmentChips.tsx desktop/src/components/AttachmentChips.test.tsx
git commit -m "feat(desktop): redesign attachment chips as rounded cards with layered close button"
```

---

### Task 5: Full Verification & Visual Inspection

**Files:**
- Verify only (no code edits unless visual/test issues surface)

- [ ] **Step 1: Run full desktop test suite and typecheck**

Run: `cd desktop && npm run typecheck && npm test`
Expected: PASS with 0 errors.

- [ ] **Step 2: Visual screenshot verification in light and dark themes**

Use the `ui-screenshot` skill to inspect the composer with attachment cards rendered in both light and dark themes (confirm rounded card shape, subtle bottom divider, badge contrast, and floating `×` button depth with no clipping or overlap).

- [ ] **Step 3: Run Rust/workspace CI gate if any shared checks apply**

Run: `cd yi-agent-rs && cargo fmt --all -- --check && just ci`
Expected: PASS.
