# Test-Only Dead Code & Contradictory Legacy Cleanup Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Remove test-only-alive dead code, contradictory legacy switch code, retired managed-plugin migration code, stale `allow(dead_code)` exemptions, and misplaced test harness files across Rust crates and Desktop frontend, while syncing project-management docs.

**Architecture:** Five independent cleanup tasks ordered from Rust crates (`yi-agent-supervisors`, `yi-agent-kanban-runner`, `yi-agent-tools` / `yi-agent-mcp` / `yi-agent`) to Desktop Tauri + TS (`desktop/src-tauri`, `desktop/src`), followed by workspace-wide `just ci` and Desktop verification. No behavioral changes to any production path.

**Tech Stack:** Rust workspace (`yi-agent-rs/`, `cargo`, `just ci`), Desktop Tauri (`desktop/src-tauri/`, `cargo test`), Desktop React/TypeScript (`desktop/`, `tsc`, `vitest`, `vite build`).

**Design Spec:** `docs/superpowers/specs/2026-12-13-dead-code-legacy-cleanup-design.md`

### Global Constraints

- **Dependency order:** This card depends on `2026-12-13-dead-abstraction-cleanup-design-2026-12-13-dead-abstraction-cleanup` so `yi-agent-kanban-runner/src/migrate.rs` is not modified concurrently. Do NOT touch `PrefixExtractor` / `LlmPrefixExtractor` (handled by that card).
- **Do NOT touch:** `yi-agent-runtime/src/migrate.rs`, `desktop/src/lib/generated/*`, or any `#[tauri::command]` registration.
- **Keep `antiFlash.test.ts` behavioral coverage intact:** Only relocate `antiFlashTestHarness.ts` from `desktop/src/lib/` to `desktop/src/test/` and update its imports.
- **Formatting & CI:** Run `cargo fmt --all` in `yi-agent-rs/` before final commit; `cd yi-agent-rs && just ci` plus Desktop `tsc` / `vitest` / `build` / `src-tauri cargo test` must all pass.
- **Commit hygiene:** Conventional commits, <=72 chars first line, no `Co-Authored-By:` trailers.

---

### Task 1: Remove Contradictory `yi-agent-supervisors/src/switch.rs`

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/src/switch.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/lib.rs`
- Modify: `docs/project-management/superpowers-kanban.md`

**Interfaces:**
- Produces: `yi-agent-supervisors` no longer exports `switch`; `yi-agent-kanban-core/src/switch.rs` remains the sole switch resolution implementation.

- [ ] **Step 1: Verify zero workspace callers of `yi_agent_supervisors::switch` / `resolve_bool`**

Run: `grep -rnE "yi_agent_supervisors::switch|resolve_bool" yi-agent-rs/crates desktop/src-tauri || true`
Expected: Matches only inside `yi-agent-rs/crates/yi-agent-supervisors/src/switch.rs`.

- [ ] **Step 2: Delete `switch.rs` and remove module export**

1. Delete `yi-agent-rs/crates/yi-agent-supervisors/src/switch.rs`.
2. In `yi-agent-rs/crates/yi-agent-supervisors/src/lib.rs`, delete `pub mod switch;`.

- [ ] **Step 3: Sync `docs/project-management/superpowers-kanban.md`**

In `docs/project-management/superpowers-kanban.md`, under the 2026-11-30 graduation entry (around line 215, where `yi-agent-kanban-core` `switch::resolve` is documented), append a brief note that the obsolete `yi-agent-supervisors/src/switch.rs` (`resolve_bool` with `None/None -> false`) has been removed so `yi-agent-kanban-core/src/switch.rs` is the sole truth source.

- [ ] **Step 4: Run tests and commit**

Run: `cd yi-agent-rs && cargo test -p yi-agent-supervisors --all-features && cargo clippy -p yi-agent-supervisors --all-targets --all-features -- -D warnings`
Expected: PASS, 0 warnings.

```bash
git add -A yi-agent-rs/crates/yi-agent-supervisors/ docs/project-management/superpowers-kanban.md
git commit -m "refactor(supervisors): remove unused contradictory switch module"
```

---

### Task 2: Retire `yi-agent-kanban-runner/src/migrate.rs` & `tests/managed_migration.rs`

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-kanban-runner/src/migrate.rs`
- Delete: `yi-agent-rs/crates/yi-agent-kanban-runner/tests/managed_migration.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/Cargo.toml`
- Modify: `docs/project-management/superpowers-kanban.md`

**Interfaces:**
- Produces: `yi-agent-kanban-runner` no longer exports `migrate` or carries unused `toml` dependency; `service.rs::migrate_legacy_running` remains untouched.

- [ ] **Step 1: Verify zero production callers of `yi_agent_kanban_runner::migrate` and `toml`**

Run:
```bash
grep -rnE "yi_agent_kanban_runner::migrate|crate::migrate" yi-agent-rs/crates || true
grep -rnE "toml::|use toml" yi-agent-rs/crates/yi-agent-kanban-runner || true
```
Expected: `migrate` matches only in `tests/managed_migration.rs`; `toml` has 0 matches.

- [ ] **Step 2: Delete `migrate.rs`, `tests/managed_migration.rs`, module export, and unused `toml` dep**

1. Delete `yi-agent-rs/crates/yi-agent-kanban-runner/src/migrate.rs`.
2. Delete `yi-agent-rs/crates/yi-agent-kanban-runner/tests/managed_migration.rs`.
3. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/lib.rs`, delete `pub mod migrate;`.
4. In `yi-agent-rs/crates/yi-agent-kanban-runner/Cargo.toml`, delete `toml = "0.8"` (keep `sha2 = "0.10"`, which is still used by `quota.rs` and `service.rs`).

- [ ] **Step 3: Sync `docs/project-management/superpowers-kanban.md`**

In `docs/project-management/superpowers-kanban.md`, note that the retired managed-plugin adoption migration module (`yi-agent-kanban-runner/src/migrate.rs` and `tests/managed_migration.rs`) has been removed (unrelated to `service.rs::migrate_legacy_running`).

- [ ] **Step 4: Run tests and commit**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-runner --all-features && cargo clippy -p yi-agent-kanban-runner --all-targets --all-features -- -D warnings`
Expected: PASS, 0 warnings.

```bash
git add -A yi-agent-rs/crates/yi-agent-kanban-runner/ docs/project-management/superpowers-kanban.md
git commit -m "refactor(kanban-runner): remove retired managed-plugin migrate module"
```

---

### Task 3: Remove Rust Dead Functions & Tighten `subagent_tree.rs` `allow(dead_code)`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs`
- Modify: `yi-agent-rs/crates/yi-agent-mcp/src/manager.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/subagent_tree.rs`

**Interfaces:**
- Produces: Zero dead `truncate_output` / `fingerprint_changed` functions; `subagent_tree.rs` compiles cleanly under `clippy -D warnings` without file-level `#![allow(dead_code)]`.

- [ ] **Step 1: Remove `truncate_output` in `yi-agent-tools/src/shell/bash.rs`**

1. In `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs`, delete lines 533-547 (`/// Legacy helper kept for compatibility...` through the closing `}` of `fn truncate_output`).
2. In lines 459-464, update the comment to remove the stale reference to `truncate_output` (e.g., explain that `append_with_truncation` already capped the buffer at `MAX_OUTPUT_BYTES`, and `*_truncated` + `*_skipped` supply the info `format_truncated` needs to build the prefix).

- [ ] **Step 2: Remove `fingerprint_changed` in `yi-agent-mcp/src/manager.rs`**

1. Check callers of `config_fingerprint` in `yi-agent-rs/crates/yi-agent-mcp`:
   Run: `grep -rn "config_fingerprint" yi-agent-rs/crates/yi-agent-mcp`
2. Delete lines 500-513 (`fingerprint_changed` doc comment, `#[allow(dead_code)]`, and function body) in `yi-agent-rs/crates/yi-agent-mcp/src/manager.rs`.
3. If `config_fingerprint` now has zero callers (outside its own definition), remove it too so `clippy -D warnings` stays clean; if it is still called by other methods or tests, keep it.

- [ ] **Step 3: Remove file-level `#![allow(dead_code)]` in `yi-agent/src/tui/subagent_tree.rs`**

1. In `yi-agent-rs/crates/yi-agent/src/tui/subagent_tree.rs`, delete lines 13-16 (the stale comment about later tasks and `#![allow(dead_code)]`).
2. Run clippy to verify whether any item in `subagent_tree.rs` is genuinely unused; if any is flagged, remove it or gate test-only helpers with `#[cfg(test)]` — do NOT re-add `#![allow(dead_code)]`.

- [ ] **Step 4: Run targeted tests and clippy, then commit**

Run:
```bash
cd yi-agent-rs && \
  cargo test -p yi-agent-tools --lib shell::bash && \
  cargo test -p yi-agent-mcp --lib && \
  cargo test -p yi-agent --lib tui::subagent_tree && \
  cargo clippy -p yi-agent-tools -p yi-agent-mcp -p yi-agent --all-targets --all-features -- -D warnings
```
Expected: PASS, 0 warnings.

```bash
git add -A yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs \
           yi-agent-rs/crates/yi-agent-mcp/src/manager.rs \
           yi-agent-rs/crates/yi-agent/src/tui/subagent_tree.rs
git commit -m "refactor: remove dead bash/mcp helpers and stale subagent_tree allow(dead_code)"
```

---

### Task 4: Remove `centered_at_top` Shim in `desktop/src-tauri/src/island.rs`

**Files:**
- Modify: `desktop/src-tauri/src/island.rs`

**Interfaces:**
- Produces: `island.rs` no longer exports `centered_at_top`; both top-edge centering unit tests directly assert `position_for_notch`.

- [ ] **Step 1: Delete `centered_at_top` and update its 2 unit tests**

1. In `desktop/src-tauri/src/island.rs`, delete lines 99-103 (`pub fn centered_at_top` and its comment).
2. In `desktop/src-tauri/src/island.rs`:
   - Line 893 (`centres_horizontally_at_the_top_edge`): change `super::centered_at_top(1440.0, 900.0, 320.0)` to `super::position_for_notch(1440.0, 320.0)`.
   - Line 901 (`clamps_to_zero_when_wider_than_the_screen`): change `super::centered_at_top(200.0, 900.0, 320.0)` to `super::position_for_notch(200.0, 320.0)`.

- [ ] **Step 2: Run Tauri Rust tests and commit**

Run: `cd desktop/src-tauri && cargo test`
Expected: PASS (including `island::tests::centres_horizontally_at_the_top_edge` and `clamps_to_zero_when_wider_than_the_screen`).

```bash
git add desktop/src-tauri/src/island.rs
git commit -m "refactor(desktop): remove unused centered_at_top shim in island"
```

---

### Task 5: Remove Desktop TS Dead Modules, Relocate Test Harness & Fix Docs

**Files:**
- Delete: `desktop/src/lib/boardRefresh.ts`
- Delete: `desktop/src/lib/boardRefresh.test.ts`
- Delete: `desktop/src/lib/scrollCompensation.ts`
- Delete: `desktop/src/lib/scrollCompensation.test.ts`
- Move: `desktop/src/lib/antiFlashTestHarness.ts` -> `desktop/src/test/antiFlashTestHarness.ts`
- Modify: `desktop/src/lib/antiFlash.test.ts`
- Modify: `docs/project-management/desktop.md`

**Interfaces:**
- Produces: Zero unimported `boardRefresh` / `scrollCompensation` files; `antiFlashTestHarness.ts` lives under `desktop/src/test/` alongside `subagentTraceFixtures.ts`; `desktop.md` reflects actual production/test files.

- [ ] **Step 1: Delete dead TS modules and their tests**

Delete:
- `desktop/src/lib/boardRefresh.ts`
- `desktop/src/lib/boardRefresh.test.ts`
- `desktop/src/lib/scrollCompensation.ts`
- `desktop/src/lib/scrollCompensation.test.ts`

- [ ] **Step 2: Relocate `antiFlashTestHarness.ts` and update imports**

1. Run: `git mv desktop/src/lib/antiFlashTestHarness.ts desktop/src/test/antiFlashTestHarness.ts`
2. In `desktop/src/test/antiFlashTestHarness.ts` line 1, change:
   `import { SYSTEM_LIGHT_QUERY } from "./theme";`
   to:
   `import { SYSTEM_LIGHT_QUERY } from "../lib/theme";`
3. In `desktop/src/lib/antiFlash.test.ts` line 10, change:
   `} from "./antiFlashTestHarness";`
   to:
   `} from "../test/antiFlashTestHarness";`

- [ ] **Step 3: Fix stale references in `docs/project-management/desktop.md`**

1. Line 254: Update the transcript-window entry to remove the stale claim that `desktop/src/lib/scrollCompensation.ts` (`planCompensation`) and `scrollCompensation.test.ts` are wired in production; note that the unused `scrollCompensation.ts` module and its standalone test were removed.
2. Line 439: Remove `src/lib/boardRefresh.test.ts 1 + ` from the vitest test list (and update the test/file count if needed, or note the updated total after running `npx vitest run`).

- [ ] **Step 4: Run Desktop verification and commit**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run && npm run build
```
Expected: `tsc` exits 0, all vitest suites pass (including `src/lib/antiFlash.test.ts` with 10 passed), `vite build` succeeds.

```bash
git add -A desktop/src/ docs/project-management/desktop.md
git commit -m "refactor(desktop): remove dead TS modules and relocate antiFlash test harness"
```

---

### Task 6: Final Symbol-Zero Audit & Full Workspace CI Gate

**Files:**
- None (verification only; format if needed).

- [ ] **Step 1: Symbol-zero grep audit**

Run:
```bash
grep -rnE "yi_agent_supervisors::switch|resolve_bool|yi_agent_kanban_runner::migrate|fn truncate_output|fn fingerprint_changed" yi-agent-rs/crates || true
grep -rn "centered_at_top" desktop/src-tauri/src || true
grep -rnE "boardRefresh|scrollCompensation" desktop/src || true
grep -rn "allow(dead_code)" yi-agent-rs/crates/yi-agent/src/tui/subagent_tree.rs || true
test ! -e desktop/src/lib/antiFlashTestHarness.ts && test -f desktop/src/test/antiFlashTestHarness.ts
```
Expected: All grep commands return empty; `antiFlashTestHarness.ts` exists only under `desktop/src/test/`.

- [ ] **Step 2: Format and run full Rust CI (`just ci`)**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: All 24 `just ci` gates pass with exit code 0.

- [ ] **Step 3: Re-confirm Desktop Tauri + TS checks**

Run:
```bash
cd desktop/src-tauri && cargo test && cd .. && npx tsc --noEmit && npx vitest run && npm run build
```
Expected: All pass with exit code 0.
