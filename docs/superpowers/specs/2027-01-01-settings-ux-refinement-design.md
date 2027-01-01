# Settings UX Refinement: Flat Single-Layer Cards, Runtime Subpages & Pull-Down Search

**Date:** 2027-01-01
**Status:** Approved for implementation
**Scope:** `desktop/` Settings UI (`SettingsDialog`, `SettingsKanbanTab`, `SettingsRuntimeTab`, `SettingsRemoteTab`, `RemoteSettings`, `SettingsMcpTab`, `SettingsSkillsTab`, `SettingsPrimitives`, i18n messages, CSS, and unit tests)

## 1. Background & Goals

The desktop and mobile Settings dialog has accumulated three usability and visual friction points:
1. **Nested borders ("框框套框框")**: Inside `SettingsSection` cards, several tabs render additional bordered sub-cards—most prominently the Kanban tab's "当前生效上限" (Effective limit) and "当前活跃会话" (Running sessions) metrics, as well as pairing code/workspace sub-containers and code blocks in Remote/MCP/Skills tabs. This adds visual clutter.
2. **Overloaded Runtime tab**: `SettingsRuntimeTab` currently renders all 6 parameter groups (19 fields total: `agent`, `compact`, `vision`, `tui`, `startup`, `power`) expanded on a single long scrolling page, making it hard to scan.
3. **No Settings Search**: With 11 top-level tabs and 19 runtime parameters, finding a specific setting requires manually clicking through tabs.

### Goals
1. **Single-layer card visual rule**: Keep one light outer `SettingsSection` card per logical group, and eliminate nested bordered boxes inside cards. Use hairline dividers (`divide-y` / `divide-x`), whitespace, or borderless subtle surface fills instead.
2. **Two-level Runtime navigation**: Turn the Runtime tab's first level into a clean category directory card; clicking any group pushes into a second-level detail view with breadcrumb/back navigation while preserving unsaved drafts across groups.
3. **Apple-style pull-down search**: Add a search bar that stays hidden by default and reveals on pull-down at the top of the desktop left navigation rail (and mobile category list), plus `Cmd/Ctrl+F` shortcut support, searching across all visible tabs, setting items, and runtime groups/fields with direct jump + highlight.

### Non-Goals
- No backend RPC contract changes (`settings/read`, `settings/write`, `kanban/settingsRead`, etc. remain unchanged).
- No redesign of `Modal` shell sizing or mobile full-screen routing architecture beyond adding level-2 back-step support for Runtime and pull-down search on the mobile category list.

---

## 2. Design Details

### 2.1 Single-Layer Cards (No Nested Boxes)

**Visual rule:**
- Every logical section uses a single outer `SettingsSection` card (`rounded-xl border border-line bg-surface/55`).
- Inside a `SettingsSection` card (or equivalent single-layer card), **never** nest another bordered container (`border border-line`) for layout grouping. Use hairline dividers (`divide-x divide-line` / `divide-y divide-line`), padding, or borderless subtle fills (`bg-panel/45`) instead. Interactive controls (`input`, `select`, `button`, `SettingsSegmentedControl`, `SettingsBanner` alerts) keep their own control styling.

**Concrete updates across tabs:**
1. **`SettingsKanbanTab` (`kanban-live`)**:
   - Remove the `rounded-lg border border-line bg-panel/60` outer boxes from both "当前生效上限" (`data-testid="kanban-effective-limit"`) and "当前活跃会话" (`data-testid="kanban-running-sessions"`).
   - Render the two KPI blocks side-by-side inside the `kanban-live` `SettingsSection` body using `grid grid-cols-2 divide-x divide-line` (each cell `px-4 py-3.5`, with `bodyClassName=""` or `p-0` so the divider runs cleanly inside the single card; any `refreshError` banner sits below with a `border-t border-line px-4 py-3` container).
2. **`SettingsRemoteTab`**:
   - Pairing code display (`aria-label={t("settings.remote.pairCodeLabel")}`): remove `border border-line`, keep borderless `rounded-lg bg-panel/60 px-4 py-3 font-mono text-2xl ...`.
   - QR code container: keep `bg-white` quiet zone for contrast compliance, remove `border border-line` (`rounded-xl bg-white p-3 shadow-xs`). Placeholder keeps subtle dashed outline or borderless `bg-panel/50` (`rounded-xl bg-panel/50`).
3. **`RemoteSettings`**:
   - In the server item card's workspace list wrapper (`mt-3 rounded-lg border border-line bg-panel/45 p-2.5`), remove `border border-line` and `rounded-lg` box chrome; separate it with a hairline top divider (`mt-3 border-t border-line/60 pt-2.5`) or borderless `rounded-lg bg-panel/40 p-2.5`.
4. **`SettingsMcpTab` & `SettingsSkillsTab`**:
   - In `AddMcpHelp` and `AddSkillHelp`, remove `border border-line` from the `<pre>` code block inside the help card; use borderless `rounded-lg bg-panel/55 p-3 font-mono text-xs text-fg-muted`.

---

### 2.2 Runtime Tab Two-Level Navigation

#### Level 1: Category Directory
- Renders a single `SettingsSection` (with `bodyClassName="divide-y divide-line"`) listing all visible runtime groups in `GROUP_ORDER` (`agent`, `compact`, `vision`, `tui` [desktop only], `startup`, `power`, plus any unknown backend groups appended in `extra`).
- Each directory row is a full-width `<button type="button" data-runtime-group={group}>`:
  - Left: group title (`groupLabels[group] ?? group`) + one-line hint (`groupHints[group]`).
  - Right:
    - If any field in that group is dirty (in `dirtyFieldKeys`), show an unsaved dot/pill (`settings.runtime.field.unsaved`, warning tone).
    - If `customCount > 0`, show `t("settings.runtime.customizedCount", { count: customCount })` subtle pill.
    - Trailing chevron `›` (`aria-hidden="true"`).
- Top banners (`notice`, `degraded` health warning, `conflicts`) remain at the top of Level 1 and Level 2 so status feedback is never hidden.
- Bottom sticky footer (`settings.json · <path>` + Undo / Save buttons) remains rendered at the bottom of `SettingsRuntimeTab` in both Level 1 and Level 2 so users who edited fields in one or more groups and returned to Level 1 can still save or undo without re-entering a subpage.

#### Level 2: Group Detail View
- Activated when `selectedGroup !== null` (and that group exists in `grouped`; if it disappears on reload/mobile switch, gracefully falls back to `null`).
- Renders:
  - A compact back-header row at the top of the detail content: `<button type="button">` with `‹` + `t("settings.runtime.backToGroups")` ("运行参数" / "Runtime") and the current group title + hint.
  - One single-layer card (`@container overflow-hidden rounded-xl border border-line bg-surface/55 divide-y divide-line`) containing only the `RuntimeFieldRow` items for `selectedGroup`.
  - Each `RuntimeFieldRow` receives `data-setting-key={field.key}` so search jump can scroll to and highlight the exact field.
- Preserves all existing three-state semantics (`null` vs set vs dirty), inline restore, conflict detection, and `subscribe` refresh.

#### Integration with `SettingsDialog` Header & Mobile Back Button
- Add controlled/optional props to `SettingsRuntimeTab`:
  - `activeGroup?: string | null`
  - `onActiveGroupChange?: (group: string | null) => void`
  - `initialGroup?: string | null` (convenience for standalone renders/tests)
  - `highlightKey?: string | null` (optional setting key to scroll into view & pulse-highlight)
- In `SettingsDialog`:
  - Holds `runtimeGroup: string | null` state (reset to `null` when closing dialog or switching away from `"runtime"` tab unless explicitly navigated via search).
  - **Desktop header breadcrumb**: when `active === "runtime"` and `runtimeGroup !== null`, displays:
    `设置 / [运行参数 (clickable button -> setRuntimeGroup(null))] / <groupLabel>`
  - **Mobile header back button**: when `active === "runtime"` and `runtimeGroup !== null`, clicking `‹` sets `runtimeGroup` to `null` (Level 2 -> Level 1) instead of jumping straight to the category list; clicking `‹` again when `runtimeGroup === null` returns to the mobile category list (`phonePane = "list"`).

---

### 2.3 Apple-Style Pull-Down Search

#### Search Index (`desktop/src/lib/settingsSearchIndex.ts`)
A pure, declarative registry + matcher module with zero React dependencies:
- **Entry shape**:
  ```ts
  export interface SettingsSearchEntry {
    id: string;
    tabId: SettingsTabId;
    /** Present when this entry targets a Runtime Level-2 group or field. */
    runtimeGroup?: string;
    /** Optional anchor key matching `data-setting-key` in the target panel. */
    settingKey?: string;
    /** Primary display title in the active locale. */
    title: string;
    /** Secondary breadcrumb path, e.g. "运行参数 › 上下文压缩" or "通用". */
    breadcrumb: string;
    /** Additional searchable text (descriptions, technical keys, bilingual aliases). */
    keywords: string[];
    /** Restrict visibility to desktop-only or dev-only when applicable. */
    desktopOnly?: boolean;
    devOnly?: boolean;
  }
  ```
- **Indexed items**:
  1. All visible top-level tabs (`general`, `features`, `runtime`, `remote`, `models`, `skills`, `mcp`, `websearch`, `kanban`, `tags`, `flags`).
  2. Concrete setting items across tabs:
     - `general`: theme (深色/浅色/跟随系统), font size (字体大小), language (语言), version/about (版本/关于)
     - `features`: dynamic island (灵动岛), inference telemetry (推理速度可视化), live stage (实时演播台), CES Demo mode
     - `remote`: remote servers / workspaces, pairing code / QR (配对码/二维码), relay URL (中继地址), paired devices (已配对设备)
     - `models`: model list / add model / default model
     - `skills`: skills directory & list
     - `mcp`: MCP master switch & servers
     - `websearch`: web search toggle, Bocha API key, base URL, count, freshness
     - `kanban`: live load (当前生效上限/当前活跃会话), default max tasks (默认并发数), auto merge (自动合并), time windows (时段规则)
     - `tags`: thread tag names (标签名称)
     - `flags` (dev only): feature flags (实验功能)
  3. All 6 Runtime groups (`agent`, `compact`, `vision`, `tui` [desktopOnly], `startup`, `power`) AND all 19 known Runtime fields (`agent.max_turns`, ..., `tui.notification_condition`), with their localized labels, descriptions, and raw dotted keys (`compact.ratio`, `power.prevent_idle_sleep`, etc.) in `keywords`.
- **Matching & ranking (`searchSettingsEntries`)**:
  - Case-insensitive substring matching across `title`, `breadcrumb`, and `keywords` (supports space-separated multi-token AND queries).
  - Ranking priority: exact title match > title prefix match > title substring match > breadcrumb/keyword match.
  - Visibility filter: only returns entries whose `tabId` is in `visibleTabIds`, respecting `isMobile` (`!entry.desktopOnly`) and `buildKind === "dev"` (`!entry.devOnly`).

#### Pull-Down Reveal & Collapse Interaction (`usePullDownSearch` / `SettingsSearchBar`)
- **Default state**: `searchOpen = false`, `query = ""`. The search bar container collapses cleanly (`max-h-0 opacity-0 overflow-hidden pointer-events-none`) so it occupies zero visual space when closed.
- **Desktop trigger (left `<nav>` rail)**:
  - `onWheel` listener on the left `<nav>`: when `nav.scrollTop <= 0` and `e.deltaY < 0` (scrolling up / pulling down at top), accumulate upward delta (`pullAccum`). Once `pullAccum >= 36`, open search (`setSearchOpen(true)`) and focus the `<input>`. Reset accumulator on idle (> 250ms) or downward scroll.
  - When `searchOpen && query.trim() === ""` and user scrolls down (`e.deltaY > 0` accumulating `>= 36`), collapse search (`setSearchOpen(false)`).
- **Mobile trigger (category list `<nav className="settings-categories">`)**:
  - `onTouchStart` / `onTouchMove` / `onTouchEnd`: when `list.scrollTop <= 0`, track downward finger delta (`clientY - startY`). Once delta `>= 36px`, open search and focus the `<input>`.
- **Keyboard shortcut & Escape**:
  - Inside `SettingsDialog` (when `open === true`), `Cmd+F` (macOS) or `Ctrl+F` prevents default browser find, opens the search bar, and focuses the input.
  - Pressing `Escape` while search is open:
    - If `query` is non-empty: clears `query` (stops propagation so `Modal` does NOT close).
    - If `query` is empty: closes search (`setSearchOpen(false)`) and stops propagation so `Modal` does NOT close.
    - Pressing `Escape` again when search is closed closes `SettingsDialog` as before.
- **Clear / Cancel control**:
  - Search input shows a clear (`×`) button when `query` is non-empty, and a subtle cancel/close trigger when open so pointer/touch users can also dismiss it explicitly.

#### Search Results & Jump-to-Highlight
- **Results display**:
  - When `searchOpen && query.trim().length > 0`:
    - Desktop: the left `<nav>` replaces the tab list with the scrollable search result list (`role="listbox"`).
    - Mobile: the category list replaces category rows with the scrollable search result list.
  - Each result row displays `entry.title` and secondary `entry.breadcrumb`.
  - Keyboard navigation inside the search input: `ArrowDown` / `ArrowUp` moves active highlight index (`aria-activedescendant`), `Enter` activates the highlighted result.
  - Empty state: shows `t("settings.search.empty")` ("未找到匹配的设置项" / "No matching settings").
- **Activation behavior**:
  - Switches `active` tab to `entry.tabId`.
  - On mobile, transitions `phonePane` to `"panel"`.
  - If `entry.tabId === "runtime"`, sets `runtimeGroup` to `entry.runtimeGroup ?? null`.
  - Sets `highlightTarget = { key: entry.settingKey ?? null, seq: ++seq }`.
  - Target panels attach `data-setting-key="..."` on key rows/sections (e.g., `RuntimeFieldRow` uses `field.key`, `SettingsGeneralTab` uses `"general.theme"`, `"general.fontScale"`, `"general.language"`, `"general.version"`, `SettingsKanbanTab` uses `"kanban.live"`, `"kanban.default"`, `"kanban.autoMerge"`, `"kanban.windows"`, etc.).
  - An effect in `SettingsDialog` locates `[data-setting-key="<key>"]` inside the active panel (retrying briefly via `requestAnimationFrame` / short observer when async tabs like Runtime finish loading), calls `scrollIntoView({ block: "center", behavior: "smooth" })`, and applies a `.settings-highlight-pulse` CSS class (subtle accent/raised pulse animation for ~1.2s, respecting `prefers-reduced-motion`).

---

## 3. Global Constraints & Compatibility

- **i18n**: All new UI strings must be added to both `desktop/src/lib/i18n/messages/zh/settings.ts` and `desktop/src/lib/i18n/messages/en/settings.ts` with matching keys (no duplicate keys; passes `i18n.test.tsx`).
- **Accessibility**:
  - Preserve `role="tablist"`, `aria-orientation="vertical"`, and roving `tabIndex` on desktop when search results are not replacing the list.
  - Search results list uses `role="listbox"` / `role="option"` with `aria-selected`.
  - Mobile touch targets remain `>= 44px` (`min-h-11`).
- **Testing**:
  - All existing Vitest tests in `desktop/` must pass (existing `SettingsRuntimeTab.test.tsx` cases that assert field rendering directly are updated cleanly to enter the target group or pass `initialGroup`, plus new tests for Level 1/Level 2 navigation).
  - Visual verification via `cd desktop && npm run shot` (`ui-screenshot` skill) for Settings views if fixtures exist, plus `npm test` and `npm run build` in `desktop/`.
- **Branch / CI**:
  - Implementation runs in an isolated git worktree; before completion run `desktop` unit tests + typecheck/build and `just ci-fast` / `just ci` as applicable.
