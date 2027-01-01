# Settings UX Refinement Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Refine the desktop & mobile Settings UI with single-layer cards (removing nested borders, starting with Kanban's "当前生效上限" / "当前活跃会话"), two-level navigation in the Runtime tab (category directory -> group detail), and Apple-style pull-down search on the left sidebar (desktop) and category list (mobile).

**Architecture:**
1. Remove nested bordered containers inside `SettingsSection` cards across Kanban, Remote, MCP, and Skills tabs, replacing them with hairline dividers (`divide-x`/`divide-y`) or borderless subtle fills.
2. Refactor `SettingsRuntimeTab` into a controlled/uncontrolled two-level view (`activeGroup: string | null`) while preserving all existing three-state draft & save semantics at the tab root, and wire breadcrumb/mobile-back navigation in `SettingsDialog`.
3. Add a pure declarative search index (`settingsSearchIndex.ts`) + pull-down search bar (`SettingsSearchBar.tsx`) integrated into `SettingsDialog`, with `Cmd/Ctrl+F` shortcut, layered `Escape` handling, and `data-setting-key` scroll-and-pulse jump.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest + `@testing-library/react`, custom i18n dictionary (`desktop/src/lib/i18n/`).

## Global Constraints

- All new UI strings MUST be added to both `desktop/src/lib/i18n/messages/zh/settings.ts` and `desktop/src/lib/i18n/messages/en/settings.ts` with identical keys and no duplicates (must pass `desktop/src/lib/i18n/i18n.test.tsx`).
- No backend RPC contract changes (`settings/read`, `settings/write`, `kanban/settingsRead`, `kanban/settingsWrite` payloads stay unchanged).
- Preserve desktop accessibility (`role="tablist"`, `aria-orientation="vertical"`, roving `tabIndex` when not showing search results; `role="listbox"` / `role="option"` for search results) and mobile `>= 44px` (`min-h-11`) touch targets.
- Never commit directly to `main`; implement in an isolated worktree and verify with `cd desktop && npm test` and `cd desktop && npm run build`.
- Commit messages follow conventional commits (`<= 72` chars first line), no `Co-Authored-By` trailer.

---

## File Structure

- **Create:**
  - `desktop/src/lib/settingsSearchIndex.ts` — Pure declarative search index & matcher covering all visible tabs, concrete setting items, and Runtime groups/fields.
  - `desktop/src/lib/settingsSearchIndex.test.ts` — Unit tests for bilingual matching, ranking, mobile/desktop & dev/release visibility filtering.
  - `desktop/src/components/settings/SettingsSearchBar.tsx` — Pull-down revealable search bar component + wheel/touch pull-down helper hook.
  - `desktop/src/components/settings/SettingsSearchBar.test.tsx` — Unit tests for pull-down reveal, scroll-down collapse, keyboard navigation, and clear/cancel behavior.
- **Modify:**
  - `desktop/src/lib/i18n/messages/zh/settings.ts` — Add Chinese strings for Runtime back button & search bar UI.
  - `desktop/src/lib/i18n/messages/en/settings.ts` — Add matching English strings.
  - `desktop/src/components/SettingsKanbanTab.tsx` — Remove nested bordered boxes around "当前生效上限" and "当前活跃会话"; add `data-setting-key` anchors.
  - `desktop/src/components/SettingsKanbanTab.test.tsx` — Assert flat single-layer KPI layout without nested bordered boxes.
  - `desktop/src/components/SettingsRemoteTab.tsx` — Remove inner borders on pairing code and QR containers; add `data-setting-key` anchors.
  - `desktop/src/RemoteSettings.tsx` — Remove inner bordered box around workspace list inside server card.
  - `desktop/src/components/SettingsMcpTab.tsx` — Remove inner border on help `<pre>` block; add `data-setting-key` anchors.
  - `desktop/src/components/SettingsSkillsTab.tsx` — Remove inner border on help `<pre>` block; add `data-setting-key` anchors.
  - `desktop/src/components/RuntimeFieldRow.tsx` — Attach `data-setting-key={field.key}` on each row.
  - `desktop/src/components/SettingsRuntimeTab.tsx` — Implement Level-1 category directory & Level-2 group detail view with `activeGroup` / `onActiveGroupChange` / `initialGroup`.
  - `desktop/src/components/SettingsRuntimeTab.test.tsx` — Update existing field-level tests to open the group (or pass `initialGroup`) and add tests for Level-1 directory, Level-2 navigation, and cross-group draft persistence.
  - `desktop/src/components/SettingsGeneralTab.tsx`, `SettingsFeaturesTab.tsx`, `SettingsWebSearchTab.tsx`, `SettingsTagsTab.tsx` — Add `data-setting-key` anchors for search jump-to-highlight.
  - `desktop/src/components/SettingsDialog.tsx` — Wire Runtime Level-2 breadcrumb & mobile two-step back, integrate pull-down search bar + `Cmd/Ctrl+F` + layered `Escape` + jump-to-highlight pulse.
  - `desktop/src/components/SettingsDialog.test.tsx` — Add tests for Runtime breadcrumb/back, pull-down search reveal/dismiss, `Cmd/Ctrl+F`, `Escape` layering, and cross-tab / Runtime Level-2 jump.
  - `desktop/src/index.css` — Add `.settings-highlight-pulse` keyframe animation (with `prefers-reduced-motion` guard).

---

### Task 1: Add i18n Keys & Highlight Pulse CSS

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts`
- Modify: `desktop/src/lib/i18n/messages/en/settings.ts`
- Modify: `desktop/src/index.css`
- Test: `desktop/src/lib/i18n/i18n.test.tsx`

**Interfaces:**
- Produces i18n keys:
  - `"settings.runtime.backToGroups"`
  - `"settings.search.placeholder"`
  - `"settings.search.ariaLabel"`
  - `"settings.search.clear"`
  - `"settings.search.cancel"`
  - `"settings.search.empty"`
  - `"settings.search.resultsAria"`
- Produces CSS class: `.settings-highlight-pulse` in `desktop/src/index.css`.

- [ ] **Step 1: Add new keys to `zh/settings.ts` and `en/settings.ts`**

In `desktop/src/lib/i18n/messages/zh/settings.ts`, add under the runtime section and a new search section:
```ts
  "settings.runtime.backToGroups": "运行参数",

  // ─── 搜索 ────────────────────────────────────────────────────────────────
  "settings.search.placeholder": "搜索设置…",
  "settings.search.ariaLabel": "搜索设置",
  "settings.search.clear": "清除搜索",
  "settings.search.cancel": "收起搜索",
  "settings.search.empty": "未找到匹配的设置项",
  "settings.search.resultsAria": "设置搜索结果",
```

In `desktop/src/lib/i18n/messages/en/settings.ts`, add the matching keys:
```ts
  "settings.runtime.backToGroups": "Runtime",

  // ─── Search ──────────────────────────────────────────────────────────────
  "settings.search.placeholder": "Search settings…",
  "settings.search.ariaLabel": "Search settings",
  "settings.search.clear": "Clear search",
  "settings.search.cancel": "Close search",
  "settings.search.empty": "No matching settings",
  "settings.search.resultsAria": "Settings search results",
```

- [ ] **Step 2: Add `.settings-highlight-pulse` animation to `desktop/src/index.css`**

Append near the settings CSS block in `desktop/src/index.css`:
```css
@keyframes settings-highlight-pulse {
  0% {
    background-color: color-mix(in srgb, var(--color-raised) 85%, transparent);
  }
  100% {
    background-color: transparent;
  }
}

.settings-highlight-pulse {
  animation: settings-highlight-pulse 1.2s ease-out;
}

@media (prefers-reduced-motion: reduce) {
  .settings-highlight-pulse {
    animation: none;
  }
}
```

- [ ] **Step 3: Run i18n parity test**

Run: `cd desktop && npx vitest run src/lib/i18n/i18n.test.tsx`
Expected: PASS (all keys balanced between `zh` and `en`, zero duplicates).

- [ ] **Step 4: Commit**

```bash
git add desktop/src/lib/i18n/messages/zh/settings.ts desktop/src/lib/i18n/messages/en/settings.ts desktop/src/index.css
git commit -m "feat(settings): add i18n keys and highlight pulse animation"
```

---

### Task 2: Eliminate Nested Boxes Across Settings Tabs (Kanban, Remote, MCP, Skills)

**Files:**
- Modify: `desktop/src/components/SettingsKanbanTab.tsx:685-734`
- Modify: `desktop/src/components/SettingsKanbanTab.test.tsx`
- Modify: `desktop/src/components/SettingsRemoteTab.tsx:268-315`
- Modify: `desktop/src/RemoteSettings.tsx:710-725`
- Modify: `desktop/src/components/SettingsMcpTab.tsx:310-330`
- Modify: `desktop/src/components/SettingsSkillsTab.tsx:240-269`

**Interfaces:**
- Visual contract: `SettingsKanbanTab` `kanban-live` renders the two KPI metrics side-by-side inside the single `SettingsSection` card separated by `divide-x divide-line`, with NO inner `border` boxes around "当前生效上限" or "当前活跃会话".

- [ ] **Step 1: Write failing test in `desktop/src/components/SettingsKanbanTab.test.tsx`**

Add a test case verifying that the two KPI cells inside `[data-settings-section="kanban-live"]` do not wrap themselves in inner bordered boxes:
```tsx
  it("renders effective limit and running sessions without nested bordered boxes", async () => {
    render(<SettingsKanbanTab call={makeCall()} />);
    const effective = await screen.findByTestId("kanban-effective-limit");
    const running = screen.getByTestId("kanban-running-sessions");
    const effectiveCell = effective.parentElement!;
    const runningCell = running.parentElement!;
    expect(effectiveCell.className).not.toContain("border");
    expect(runningCell.className).not.toContain("border");
    expect(effectiveCell.parentElement?.className).toContain("divide-x");
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/SettingsKanbanTab.test.tsx -t "without nested bordered boxes"`
Expected: FAIL (`effectiveCell.className` currently contains `border border-line`).

- [ ] **Step 3: Flatten `kanban-live` KPIs in `SettingsKanbanTab.tsx`**

Replace lines 701-733 of `desktop/src/components/SettingsKanbanTab.tsx`:
```tsx
        bodyClassName=""
      >
        <div
          data-setting-key="kanban.live"
          className="grid grid-cols-2 divide-x divide-line"
        >
          <div className="px-4 py-3.5">
            <div className="text-xs text-fg-muted">
              {tr("settings.kanban.live.effective")}
            </div>
            <div
              className="mt-1 text-2xl font-medium tabular-nums text-fg"
              data-testid="kanban-effective-limit"
            >
              {live.effective_limit}
            </div>
          </div>
          <div className="px-4 py-3.5">
            <div className="text-xs text-fg-muted">
              {tr("settings.kanban.live.running")}
            </div>
            <div
              className="mt-1 text-2xl font-medium tabular-nums text-fg"
              data-testid="kanban-running-sessions"
            >
              {live.running_sessions}
            </div>
          </div>
        </div>
        {refreshError && (
          <div className="border-t border-line px-4 py-3">
            <SettingsBanner tone="danger" role="alert">
              {refreshError}
            </SettingsBanner>
          </div>
        )}
      </SettingsSection>
```

- [ ] **Step 4: Remove nested inner borders in `SettingsRemoteTab.tsx`, `RemoteSettings.tsx`, `SettingsMcpTab.tsx`, `SettingsSkillsTab.tsx`**

1. `desktop/src/components/SettingsRemoteTab.tsx`:
   - Line 272 (pair code): change `rounded-lg border border-line bg-panel px-4 py-3` -> `rounded-lg bg-panel/60 px-4 py-3`.
   - Line 301 (QR white quiet zone): change `rounded-xl border border-line bg-white p-3 shadow-sm` -> `rounded-xl bg-white p-3 shadow-xs`.
   - Line 311 (QR placeholder): change `rounded-xl border border-dashed border-line bg-panel/60` -> `rounded-xl bg-panel/50`.
2. `desktop/src/RemoteSettings.tsx`:
   - Line 712 (server workspaces wrapper): change `mt-3 rounded-lg border border-line bg-panel/45 p-2.5` -> `mt-3 border-t border-line/60 pt-2.5`.
3. `desktop/src/components/SettingsMcpTab.tsx`:
   - Line 318 (`AddMcpHelp` `<pre>`): change `mt-3 overflow-x-auto rounded-lg border border-line bg-surface p-2` -> `mt-3 overflow-x-auto rounded-lg bg-panel/55 p-3`.
4. `desktop/src/components/SettingsSkillsTab.tsx`:
   - Line 260 (`AddSkillHelp` `<pre>`): change `mt-2 overflow-x-auto rounded-lg border border-line bg-surface p-2` -> `mt-2 overflow-x-auto rounded-lg bg-panel/55 p-3`.

- [ ] **Step 5: Run affected tab tests**

Run: `cd desktop && npx vitest run src/components/SettingsKanbanTab.test.tsx src/components/SettingsRemoteTab.test.tsx src/RemoteSettings.test.tsx src/components/SettingsMcpTab.test.tsx src/components/SettingsSkillsTab.test.tsx`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/SettingsKanbanTab.tsx desktop/src/components/SettingsKanbanTab.test.tsx desktop/src/components/SettingsRemoteTab.tsx desktop/src/RemoteSettings.tsx desktop/src/components/SettingsMcpTab.tsx desktop/src/components/SettingsSkillsTab.tsx
git commit -m "style(settings): flatten nested borders into single-layer cards"
```

---

### Task 3: Refactor `SettingsRuntimeTab` into Two-Level Menu (Directory -> Group Detail)

**Files:**
- Modify: `desktop/src/components/RuntimeFieldRow.tsx`
- Modify: `desktop/src/components/SettingsRuntimeTab.tsx`
- Modify: `desktop/src/components/SettingsRuntimeTab.test.tsx`

**Interfaces:**
- Produces `SettingsRuntimeTab` props:
  ```ts
  {
    call: RuntimeSettingsCall;
    isMobile?: boolean;
    subscribe?: (listener: () => void) => () => void;
    /** Controlled active Level-2 group key (`null` = Level-1 directory). */
    activeGroup?: string | null;
    /** Notifies host when user enters a group or navigates back to Level-1. */
    onActiveGroupChange?: (group: string | null) => void;
    /** Initial group when uncontrolled (useful for deep links & standalone tests). */
    initialGroup?: string | null;
  }
  ```
- Produces `data-runtime-group={group}` on Level-1 directory buttons and `data-setting-key={field.key}` on `RuntimeFieldRow` root containers.

- [ ] **Step 1: Add `data-setting-key={field.key}` to `RuntimeFieldRow.tsx`**

In `desktop/src/components/RuntimeFieldRow.tsx`, add `data-setting-key={field.key}` to both the `fullWidth` (`data-layout="full-width"`) and `split` (`data-layout="split"`) root `<div>` elements.

- [ ] **Step 2: Write failing tests for two-level navigation in `SettingsRuntimeTab.test.tsx`**

Add a new `describe("two-level navigation", ...)` block in `desktop/src/components/SettingsRuntimeTab.test.tsx`:
```tsx
describe("SettingsRuntimeTab two-level navigation", () => {
  it("renders a clean Level-1 group directory by default without field inputs", async () => {
    const call = callWith([
      field({ key: "agent.max_turns", group: "agent", value: 500 }),
      field({ key: "compact.ratio", group: "compact", label: "压缩比例", value: null, default: "0.8" }),
    ]);
    render(<SettingsRuntimeTab call={call} />);
    expect(await screen.findByRole("button", { name: /Agent/ })).toBeTruthy();
    expect(screen.getByRole("button", { name: /上下文压缩/ })).toBeTruthy();
    expect(screen.getByText("已自定义 1 项")).toBeTruthy();
    // Level-1 should not render detail field inputs
    expect(screen.queryByLabelText("最大轮次")).toBeNull();
  });

  it("opens Level-2 detail on group click, returns to Level-1, and preserves unsaved drafts", async () => {
    const call = callWith([
      field({ key: "agent.max_turns", group: "agent", value: 500 }),
      field({ key: "compact.ratio", group: "compact", label: "压缩比例", value: null, default: "0.8" }),
    ]);
    render(<SettingsRuntimeTab call={call} />);
    fireEvent.click(await screen.findByRole("button", { name: /Agent/ }));
    const input = await screen.findByLabelText("最大轮次") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "600" } });
    // Navigate back to Level-1
    fireEvent.click(screen.getByRole("button", { name: /运行参数/ }));
    expect(screen.queryByLabelText("最大轮次")).toBeNull();
    // Unsaved draft indicator visible on Level-1 and Save stays enabled
    expect(screen.getByText("未保存")).toBeTruthy();
    const saveBtn = screen.getByRole("button", { name: /保存/ }) as HTMLButtonElement;
    expect(saveBtn.disabled).toBe(false);
    // Re-enter Agent group: edited value is preserved
    fireEvent.click(screen.getByRole("button", { name: /Agent/ }));
    expect((screen.getByLabelText("最大轮次") as HTMLInputElement).value).toBe("600");
  });
});
```

- [ ] **Step 3: Run the new tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/SettingsRuntimeTab.test.tsx -t "two-level navigation"`
Expected: FAIL (Level-1 currently renders field inputs directly).

- [ ] **Step 4: Implement two-level navigation in `SettingsRuntimeTab.tsx`**

In `desktop/src/components/SettingsRuntimeTab.tsx`:
1. Add optional props `activeGroup?: string | null`, `onActiveGroupChange?: (group: string | null) => void`, and `initialGroup?: string | null`.
2. Manage internal fallback state:
   ```tsx
   const [internalGroup, setInternalGroup] = useState<string | null>(initialGroup ?? null);
   const currentGroup = activeGroup !== undefined ? activeGroup : internalGroup;
   const setCurrentGroup = useCallback(
     (next: string | null) => {
       if (activeGroup === undefined) setInternalGroup(next);
       onActiveGroupChange?.(next);
     },
     [activeGroup, onActiveGroupChange],
   );
   ```
3. Resolve `selectedGroupData = currentGroup !== null ? (grouped.find((g) => g.group === currentGroup) ?? null) : null`.
4. Render Level-1 when `selectedGroupData === null`:
   ```tsx
   <section className="overflow-hidden rounded-xl border border-line bg-surface/55 divide-y divide-line">
     {grouped.map(({ group, fields: rows }) => {
       const customCount = rows.filter((f) => f.value !== null).length;
       const hasDirty = rows.some((f) => dirtyFieldKeys.has(f.key));
       return (
         <button
           key={group}
           type="button"
           data-runtime-group={group}
           onClick={() => setCurrentGroup(group)}
           className={`flex w-full items-center justify-between gap-4 px-4 py-3.5 text-left transition-colors hover:bg-raised/40 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-fg-muted/40 ${isMobile ? "min-h-11" : ""}`}
         >
           <div className="min-w-0 flex-1">
             <div className="text-sm font-medium text-fg">
               {groupLabels[group] ?? group}
             </div>
             {groupHints[group] ? (
               <p className="mt-0.5 text-xs text-fg-subtle">{groupHints[group]}</p>
             ) : null}
           </div>
           <div className="flex shrink-0 items-center gap-2">
             {hasDirty ? (
               <span className="rounded bg-trace-warning/15 px-1.5 py-0.5 text-[11px] font-medium text-trace-warning">
                 {t("settings.runtime.field.unsaved")}
               </span>
             ) : null}
             {customCount > 0 ? (
               <span className="rounded-full bg-raised px-2 py-0.5 text-[11px] font-normal text-fg-subtle">
                 {t("settings.runtime.customizedCount", { count: customCount })}
               </span>
             ) : null}
             <span aria-hidden="true" className="text-base text-fg-subtle">›</span>
           </div>
         </button>
       );
     })}
   </section>
   ```
5. Render Level-2 when `selectedGroupData !== null`:
   ```tsx
   <section key={selectedGroupData.group} className="space-y-3">
     <div className="flex items-start justify-between gap-3 px-0.5">
       <div className="min-w-0">
         <button
           type="button"
           onClick={() => setCurrentGroup(null)}
           className={`inline-flex items-center gap-1 text-xs font-medium text-fg-muted transition-colors hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40 ${isMobile ? "min-h-11 -ml-1 px-1" : ""}`}
         >
           <span aria-hidden="true">‹</span>
           <span>{t("settings.runtime.backToGroups")}</span>
         </button>
         <div className="mt-1 flex items-center gap-2">
           <h3 className="text-sm font-semibold text-fg">
             {groupLabels[selectedGroupData.group] ?? selectedGroupData.group}
           </h3>
           {selectedGroupData.fields.filter((f) => f.value !== null).length > 0 ? (
             <span className="rounded-full bg-raised px-2 py-0.5 text-[11px] font-normal text-fg-subtle">
               {t("settings.runtime.customizedCount", {
                 count: selectedGroupData.fields.filter((f) => f.value !== null).length,
               })}
             </span>
           ) : null}
         </div>
         {groupHints[selectedGroupData.group] ? (
           <p className="mt-0.5 text-xs text-fg-subtle">
             {groupHints[selectedGroupData.group]}
           </p>
         ) : null}
       </div>
     </div>
     <div className="@container overflow-hidden rounded-xl border border-line bg-surface/55 divide-y divide-line">
       {selectedGroupData.fields.map((field) => (
         <RuntimeFieldRow
           key={field.key}
           field={{
             ...field,
             label: fieldLabel(field, locale),
             description: fieldDescription(field, locale),
           }}
           value={values[field.key] ?? ""}
           isDirty={dirtyFieldKeys.has(field.key)}
           saving={saving}
           onChange={(next) =>
             setDraftState((state) => editRuntimeDraft(state, field.key, next))
           }
           onRestore={() => void save({ [field.key]: null })}
           labelFor={labelFor}
         />
       ))}
     </div>
   </section>
   ```

- [ ] **Step 5: Update existing field-level tests in `SettingsRuntimeTab.test.tsx`**

For existing tests in `desktop/src/components/SettingsRuntimeTab.test.tsx` that directly inspect a single group's field inputs (e.g., `field()` defaults to `group: "agent"`), pass `initialGroup="agent"` (or the relevant group key, or click into the group) so they test Level-2 field behavior cleanly while keeping Level-1 group-order/desktop-only-group tests asserting on the Level-1 directory.

- [ ] **Step 6: Run full `SettingsRuntimeTab.test.tsx`**

Run: `cd desktop && npx vitest run src/components/SettingsRuntimeTab.test.tsx`
Expected: PASS (all existing + new two-level navigation tests green).

- [ ] **Step 7: Commit**

```bash
git add desktop/src/components/RuntimeFieldRow.tsx desktop/src/components/SettingsRuntimeTab.tsx desktop/src/components/SettingsRuntimeTab.test.tsx
git commit -m "feat(settings): split runtime tab into Level-1 directory and Level-2 detail"
```

---

### Task 4: Build Declarative Settings Search Index (`settingsSearchIndex.ts`)

**Files:**
- Create: `desktop/src/lib/settingsSearchIndex.ts`
- Create: `desktop/src/lib/settingsSearchIndex.test.ts`

**Interfaces:**
- Produces:
  ```ts
  export interface SettingsSearchEntry {
    id: string;
    tabId: SettingsTabId;
    runtimeGroup?: string;
    settingKey?: string;
    title: string;
    breadcrumb: string;
    keywords: string[];
    desktopOnly?: boolean;
    devOnly?: boolean;
  }

  export function buildSettingsSearchIndex(locale: Locale): SettingsSearchEntry[];

  export function searchSettingsEntries(
    entries: readonly SettingsSearchEntry[],
    query: string,
    opts: {
      visibleTabIds: ReadonlySet<SettingsTabId>;
      isMobile: boolean;
      buildKind?: "dev" | "release" | "nogit";
    },
  ): SettingsSearchEntry[];
  ```

- [ ] **Step 1: Write failing tests in `desktop/src/lib/settingsSearchIndex.test.ts`**

```ts
import { describe, expect, it } from "vitest";
import {
  buildSettingsSearchIndex,
  searchSettingsEntries,
} from "./settingsSearchIndex";
import type { SettingsTabId } from "../components/SettingsDialog";

const ALL_TABS = new Set<SettingsTabId>([
  "general",
  "features",
  "runtime",
  "remote",
  "models",
  "skills",
  "mcp",
  "websearch",
  "kanban",
  "tags",
  "flags",
]);

describe("settingsSearchIndex", () => {
  it("finds runtime Level-2 fields by Chinese label, English label, or raw key", () => {
    const zh = buildSettingsSearchIndex("zh-CN");
    const byZh = searchSettingsEntries(zh, "压缩比例", {
      visibleTabIds: ALL_TABS,
      isMobile: false,
      buildKind: "release",
    });
    expect(byZh.some((e) => e.runtimeGroup === "compact" && e.settingKey === "compact.ratio")).toBe(true);

    const byKey = searchSettingsEntries(zh, "max_turns", {
      visibleTabIds: ALL_TABS,
      isMobile: false,
      buildKind: "release",
    });
    expect(byKey[0]?.runtimeGroup).toBe("agent");
    expect(byKey[0]?.settingKey).toBe("agent.max_turns");
  });

  it("filters out desktop-only entries on mobile and dev-only entries on release", () => {
    const zh = buildSettingsSearchIndex("zh-CN");
    const mobileTui = searchSettingsEntries(zh, "终端通知", {
      visibleTabIds: ALL_TABS,
      isMobile: true,
      buildKind: "release",
    });
    expect(mobileTui).toHaveLength(0);

    const releaseFlags = searchSettingsEntries(zh, "实验功能", {
      visibleTabIds: new Set<SettingsTabId>(["general", "runtime"]),
      isMobile: false,
      buildKind: "release",
    });
    expect(releaseFlags).toHaveLength(0);
  });

  it("ranks exact title matches ahead of keyword-only matches", () => {
    const zh = buildSettingsSearchIndex("zh-CN");
    const results = searchSettingsEntries(zh, "看板", {
      visibleTabIds: ALL_TABS,
      isMobile: false,
      buildKind: "release",
    });
    expect(results[0]?.tabId).toBe("kanban");
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/settingsSearchIndex.test.ts`
Expected: FAIL (`settingsSearchIndex` module not found).

- [ ] **Step 3: Implement `desktop/src/lib/settingsSearchIndex.ts`**

Create `desktop/src/lib/settingsSearchIndex.ts` registering:
1. All 11 top-level tabs (`general`, `features`, `runtime`, `remote`, `models`, `skills`, `mcp`, `websearch`, `kanban`, `tags`, `flags`).
2. Concrete setting items across tabs with their `settingKey` anchors (`general.theme`, `general.fontScale`, `general.language`, `general.version`, `features.dynamicIsland`, `features.inferenceTelemetry`, `features.liveStage`, `features.cesDemo`, `remote.pairing`, `remote.relay`, `remote.devices`, `websearch.engine`, `kanban.live`, `kanban.default`, `kanban.autoMerge`, `kanban.windows`, `tags.names`, etc.), pulling titles & descriptions from `translate(key, undefined, locale)` so Chinese & English both stay in sync.
3. All 6 Runtime groups (`agent`, `compact`, `vision`, `tui` [desktopOnly: true], `startup`, `power`) and all 19 known Runtime fields (`agent.max_turns`, `agent.max_direct_children`, `agent.max_resident_subagents`, `agent.system_prompt`, `agent.skills_catalog_budget`, `compact.ratio`, `compact.max_context_length`, `compact.user_budget_tokens`, `compact.tool_budget_tokens`, `vision.max_history_images`, `vision.max_image_dimension`, `tui.notifications`, `tui.terminal_title`, `tui.notification_method`, `tui.notification_condition`, `startup.sandbox`, `power.prevent_idle_sleep`, `power.idle_grace_minutes`, `power.remote_touch_minutes`) with `runtimeGroup`, `settingKey`, localized label/description, and raw dotted key in `keywords`.
4. `searchSettingsEntries`: tokenize `query.trim().toLowerCase().split(/\s+/)`, require every token to match somewhere in `[title, breadcrumb, ...keywords]`, filter by `visibleTabIds`, `!isMobile || !entry.desktopOnly`, `buildKind === "dev" || !entry.devOnly`, and sort by match score (exact title = 0, title prefix = 1, title substring = 2, breadcrumb/keyword = 3).

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/settingsSearchIndex.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/settingsSearchIndex.ts desktop/src/lib/settingsSearchIndex.test.ts
git commit -m "feat(settings): add declarative bilingual settings search index"
```

---

### Task 5: Build Pull-Down Search Bar Component & Hook (`SettingsSearchBar.tsx`)

**Files:**
- Create: `desktop/src/components/settings/SettingsSearchBar.tsx`
- Create: `desktop/src/components/settings/SettingsSearchBar.test.tsx`

**Interfaces:**
- Produces:
  ```ts
  export function usePullDownSearch(opts: {
    open: boolean;
    query: string;
    onOpenChange: (next: boolean) => void;
    thresholdPx?: number;
  }): {
    onWheel: (e: React.WheelEvent<HTMLElement>) => void;
    onTouchStart: (e: React.TouchEvent<HTMLElement>) => void;
    onTouchMove: (e: React.TouchEvent<HTMLElement>) => void;
    onTouchEnd: () => void;
  };

  export function SettingsSearchBar({
    open,
    query,
    onQueryChange,
    onClose,
    inputRef,
    onKeyDown,
    activeDescendantId,
    isMobile,
  }: {
    open: boolean;
    query: string;
    onQueryChange: (next: string) => void;
    onClose: () => void;
    inputRef: React.RefObject<HTMLInputElement | null>;
    onKeyDown?: (e: React.KeyboardEvent<HTMLInputElement>) => void;
    activeDescendantId?: string;
    isMobile?: boolean;
  }): JSX.Element;
  ```

- [ ] **Step 1: Write failing tests in `desktop/src/components/settings/SettingsSearchBar.test.tsx`**

```tsx
/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useRef, useState } from "react";
import { SettingsSearchBar, usePullDownSearch } from "./SettingsSearchBar";

afterEach(cleanup);

function Harness() {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const inputRef = useRef<HTMLInputElement | null>(null);
  const handlers = usePullDownSearch({ open, query, onOpenChange: setOpen });
  return (
    <div data-testid="scroller" {...handlers}>
      <SettingsSearchBar
        open={open}
        query={query}
        onQueryChange={setQuery}
        onClose={() => {
          setQuery("");
          setOpen(false);
        }}
        inputRef={inputRef}
      />
    </div>
  );
}

describe("SettingsSearchBar & usePullDownSearch", () => {
  it("stays collapsed by default and reveals on upward wheel at scrollTop=0", () => {
    render(<Harness />);
    expect(screen.queryByRole("searchbox")).toBeNull();
    const scroller = screen.getByTestId("scroller");
    Object.defineProperty(scroller, "scrollTop", { value: 0, configurable: true });
    fireEvent.wheel(scroller, { deltaY: -40 });
    expect(screen.getByRole("searchbox")).toBeTruthy();
  });

  it("collapses on downward wheel when query is empty, but stays open when query is non-empty", () => {
    render(<Harness />);
    const scroller = screen.getByTestId("scroller");
    Object.defineProperty(scroller, "scrollTop", { value: 0, configurable: true });
    fireEvent.wheel(scroller, { deltaY: -40 });
    const input = screen.getByRole("searchbox");
    fireEvent.change(input, { target: { value: "主题" } });
    fireEvent.wheel(scroller, { deltaY: 50 });
    expect(screen.getByRole("searchbox")).toBeTruthy();
    fireEvent.change(input, { target: { value: "" } });
    fireEvent.wheel(scroller, { deltaY: 50 });
    expect(screen.queryByRole("searchbox")).toBeNull();
  });

  it("reveals on mobile touch pull-down at scrollTop=0", () => {
    render(<Harness />);
    const scroller = screen.getByTestId("scroller");
    Object.defineProperty(scroller, "scrollTop", { value: 0, configurable: true });
    fireEvent.touchStart(scroller, { touches: [{ clientY: 100 }] });
    fireEvent.touchMove(scroller, { touches: [{ clientY: 145 }] });
    fireEvent.touchEnd(scroller);
    expect(screen.getByRole("searchbox")).toBeTruthy();
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/settings/SettingsSearchBar.test.tsx`
Expected: FAIL (`SettingsSearchBar` module not found).

- [ ] **Step 3: Implement `desktop/src/components/settings/SettingsSearchBar.tsx`**

Implement:
- `usePullDownSearch`: tracks upward wheel accumulation (`deltaY < 0`) when `el.scrollTop <= 0` (opening at `>= thresholdPx`, default `36`), downward wheel collapse when `open && query.trim() === ""` (`deltaY > 0` accumulating `>= thresholdPx`), and touch start/move pull-down (`clientY - startY >= thresholdPx`) when `el.scrollTop <= 0`. Resets wheel accumulator after 250ms idle.
- `SettingsSearchBar`: renders nothing interactive when `!open` (or animated wrapper with `aria-hidden={!open}` and conditional `<input type="search" role="searchbox">` so closed search never steals tab stops or pollutes accessibility tree). When `open`, renders a compact Apple-style search pill with search icon, `<input type="search">`, clear (`×`) button when `query !== ""`, and cancel/collapse button.

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/components/settings/SettingsSearchBar.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/settings/SettingsSearchBar.tsx desktop/src/components/settings/SettingsSearchBar.test.tsx
git commit -m "feat(settings): add Apple-style pull-down search bar component"
```

---

### Task 6: Wire Pull-Down Search, Runtime Breadcrumb/Back & Jump-to-Highlight in `SettingsDialog`

**Files:**
- Modify: `desktop/src/components/SettingsGeneralTab.tsx` (add `data-setting-key` on rows/sections)
- Modify: `desktop/src/components/SettingsFeaturesTab.tsx` (add `data-setting-key` on rows)
- Modify: `desktop/src/components/SettingsKanbanTab.tsx` (add `data-setting-key` on remaining sections)
- Modify: `desktop/src/components/SettingsRemoteTab.tsx` (add `data-setting-key` on sections)
- Modify: `desktop/src/components/SettingsWebSearchTab.tsx` (add `data-setting-key` on toggle/engine)
- Modify: `desktop/src/components/SettingsTagsTab.tsx` (add `data-setting-key` on section)
- Modify: `desktop/src/components/SettingsDialog.tsx`
- Modify: `desktop/src/components/SettingsDialog.test.tsx`

**Interfaces:**
- Consumes: `buildSettingsSearchIndex`, `searchSettingsEntries`, `SettingsSearchBar`, `usePullDownSearch`, `SettingsRuntimeTab` (`activeGroup`, `onActiveGroupChange`), `getGroupLabels`.
- Produces: full end-to-end Settings navigation (pull-down search, `Cmd/Ctrl+F`, layered `Escape`, Runtime Level-2 breadcrumb + mobile two-step back, and `[data-setting-key]` scroll + `.settings-highlight-pulse`).

- [ ] **Step 1: Add `data-setting-key` attributes to setting rows/sections**

Attach matching `data-setting-key` attributes matching the keys registered in `settingsSearchIndex.ts`:
- `SettingsGeneralTab.tsx`: `"general.theme"`, `"general.fontScale"`, `"general.language"`, `"general.version"`
- `SettingsFeaturesTab.tsx`: `"features.dynamicIsland"`, `"features.inferenceTelemetry"`, `"features.liveStage"`, `"features.cesDemo"`
- `SettingsKanbanTab.tsx`: `"kanban.live"` (done in Task 2), `"kanban.default"`, `"kanban.autoMerge"`, `"kanban.windows"`
- `SettingsRemoteTab.tsx`: `"remote.pairing"`, `"remote.relay"`, `"remote.devices"`
- `SettingsWebSearchTab.tsx`: `"websearch.enable"`, `"websearch.engine"`
- `SettingsTagsTab.tsx`: `"tags.names"`

- [ ] **Step 2: Write failing integration tests in `desktop/src/components/SettingsDialog.test.tsx`**

Add a `describe("pull-down search & runtime two-level breadcrumb", ...)` block testing:
1. Pressing `Cmd+F` (or `Ctrl+F`) inside `SettingsDialog` reveals and focuses the search input; typing `"压缩"` shows Runtime compact results; clicking a result switches to `runtime` tab, opens the `compact` Level-2 subpage, and shows the breadcrumb `设置 / 运行参数 / 上下文压缩`.
2. Clicking `"运行参数"` in the desktop breadcrumb returns from Level-2 to Level-1 directory.
3. On mobile (`isMobile={true}`), entering Runtime -> `compact` Level-2, clicking back `‹` once returns to Runtime Level-1, and clicking back `‹` a second time returns to the mobile category list.
4. Pressing `Escape` while search has a query clears the query without closing the dialog; pressing `Escape` again closes search without closing the dialog; pressing `Escape` a third time closes the dialog.

- [ ] **Step 3: Run the new tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/SettingsDialog.test.tsx -t "pull-down search"`
Expected: FAIL.

- [ ] **Step 4: Integrate into `SettingsDialog.tsx`**

In `desktop/src/components/SettingsDialog.tsx`:
1. Add state:
   - `runtimeGroup: string | null` (reset to `null` on close or when clicking another tab directly).
   - `searchOpen: boolean`, `searchQuery: string`, `searchCursor: number`, `highlightTarget: { key: string; seq: number } | null`.
   - `searchInputRef = useRef<HTMLInputElement | null>(null)` and `panelRef = useRef<HTMLDivElement | null>(null)`.
2. Wire `usePullDownSearch` on the desktop `<nav>` and mobile `<nav className="settings-categories">`.
3. Add `useEffect` on `open`:
   - Listen to `keydown` on `window` (capture phase so `Escape` intercepts before `Modal` closes):
     - `(e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "f"` -> `e.preventDefault()`, open search & focus input.
     - `e.key === "Escape"` when `searchOpen` -> `e.preventDefault()`, `e.stopPropagation()`, clear query if non-empty else close search.
4. Compute `searchEntries = useMemo(() => buildSettingsSearchIndex(locale), [locale])` and `searchResults = useMemo(() => searchSettingsEntries(...), [...])`.
5. Implement `activateSearchResult(entry)`:
   - `setActive(entry.tabId)`
   - `if (entry.tabId === "runtime") setRuntimeGroup(entry.runtimeGroup ?? null); else setRuntimeGroup(null);`
   - `if (isMobile) setPhonePane("panel");`
   - `if (entry.settingKey) setHighlightTarget((prev) => ({ key: entry.settingKey!, seq: (prev?.seq ?? 0) + 1 }));`
6. Add `useEffect` for `highlightTarget`:
   - Searches `panelRef.current?.querySelector(`[data-setting-key="${CSS.escape(highlightTarget.key)}"]`)` with a short MutationObserver/rAF retry (up to ~1.5s for async-loaded tabs like Runtime).
   - When found, calls `el.scrollIntoView?.({ block: "center", behavior: "smooth" })`, adds `.settings-highlight-pulse`, and removes it after 1300ms.
7. Update desktop header breadcrumb to show clickable `运行参数` + `/` + `groupLabels[runtimeGroup]` when `active === "runtime" && runtimeGroup !== null`.
8. Update mobile header `‹` back button: if `active === "runtime" && runtimeGroup !== null`, call `setRuntimeGroup(null)`; otherwise return to `"list"` as before.
9. Pass `activeGroup={runtimeGroup}` and `onActiveGroupChange={setRuntimeGroup}` to `<SettingsRuntimeTab />`.

- [ ] **Step 5: Run `SettingsDialog.test.tsx` and full desktop test suite**

Run: `cd desktop && npx vitest run src/components/SettingsDialog.test.tsx`
Expected: PASS.

Then run the full desktop test suite and production build:
Run: `cd desktop && npm test && npm run build`
Expected: PASS with zero TypeScript or test errors.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/SettingsGeneralTab.tsx desktop/src/components/SettingsFeaturesTab.tsx desktop/src/components/SettingsKanbanTab.tsx desktop/src/components/SettingsRemoteTab.tsx desktop/src/components/SettingsWebSearchTab.tsx desktop/src/components/SettingsTagsTab.tsx desktop/src/components/SettingsDialog.tsx desktop/src/components/SettingsDialog.test.tsx
git commit -m "feat(settings): integrate pull-down search, runtime breadcrumbs, and jump highlight"
```

---

### Task 7: Visual & Final Verification

**Files:**
- Verify only (no code edits unless visual inspection reveals spacing/contrast tweaks).

- [ ] **Step 1: Run desktop unit tests & build**

Run: `cd desktop && npm test && npm run build`
Expected: All tests pass, Vite build succeeds cleanly.

- [ ] **Step 2: Visual check (if Settings fixture or dev screenshot is available)**

Check available screenshot fixtures (`cd desktop && npm run shot -- --help` or inspect `desktop/scripts/`) and inspect rendered Settings dialog screenshots if supported, verifying:
- Kanban "当前生效上限" / "当前活跃会话" render cleanly without nested boxes.
- Runtime Level-1 directory and Level-2 detail spacing/alignment look crisp.
- Search bar is hidden by default and displays cleanly when pulled down.

- [ ] **Step 3: Run repository fast CI gate**

Run: `cd yi-agent-rs && just ci-fast`
Expected: PASS (no Rust regressions, secret-check clean).
