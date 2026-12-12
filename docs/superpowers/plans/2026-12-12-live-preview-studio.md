# Live Preview Studio (Experimental) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the experimental `live_preview` right-sidebar preview studio with automatic localhost dev-server detection, multi-file incremental snapshot recording, timeline rewind/playback over real HMR, and a runnable multi-file Vite demo app to verify and showcase the entire flow end-to-end.

**Architecture:** The feature is strictly gated behind `LIVE_PREVIEW_FLAG = "live_preview"` (`yi-agent-flags`, default `false`, fail-closed in `release` builds). On the backend (`yi-agent-app-server`), we add localhost URL extraction for running managed processes, a session-scoped incremental snapshot store (`~/.yi-agent/preview-snapshots/<thread_id>/`) that hooks into successful `write`/`edit` tool results and auto-restores LIVE head before `turn/start`, plus 3 RPC methods (`preview/timeline`, `preview/checkout`, `preview/setStepSkipped`) and 1 notification (`preview/snapshotAdded`). On the desktop frontend (`desktop/`), we narrow Tauri CSP `frame-src` to `http://localhost:* http://127.0.0.1:*`, add a `preview` tab to `ThreadDetailPanel` with `LivePreviewPanel`, playback controls, file capsules, Hot Reload toast, and demo-width toggle, and provide a standalone multi-file Vite demo project in `examples/live-preview-demo/` (ignored or self-contained) that can be run and showcased immediately.

**Tech Stack:** Rust (`yi-agent-flags`, `yi-agent-app-server`, `ts-rs`, `serde`, `regex`), TypeScript / React 19 / Tailwind CSS v4 / Vitest (`desktop/`), Tauri v2 (`tauri.conf.json`), Vite 6 (runnable multi-file showcase example).

## Global Constraints

- Experimental flag `live_preview` MUST default to `false` and MUST be fail-closed in `release` builds (`yi-agent-flags`).
- When `live_preview` is off: zero UI entry points rendered, zero snapshots written, zero `preview/*` side effects.
- Tauri CSP `frame-src` MUST ONLY allow `http://localhost:* http://127.0.0.1:*` (never `http:`, `https:`, or wildcards).
- Frontend URL validation MUST enforce `http:` protocol and `localhost` or `127.0.0.1` hostname before rendering `<iframe>`.
- UI styling MUST exclusively use existing `yi-agent` CSS semantic tokens (`bg-surface`, `bg-panel`, `bg-raised`, `border-line`, `text-fg`, `text-fg-muted`, `text-fg-subtle`) so light/dark/auto themes work seamlessly.
- Never commit directly to `main`; implement in a dedicated worktree branch and verify `cargo fmt --all` + `just ci` before merging.
- Any `u64` / `i64` fields in `ts-rs` exported protocol types MUST carry `#[ts(type = "number")]` and pass `just bindings-check`.

---

## File Map

| Path | Action | Responsibility |
|---|---|---|
| `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` | Modify | Register `LIVE_PREVIEW_FLAG = "live_preview"` with default `false` and expiry date |
| `yi-agent-rs/crates/yi-agent-app-server/src/preview_urls.rs` | Create | ANSI-stripping localhost URL extractor (`http://localhost:<port>`, `127.0.0.1`, `0.0.0.0` normalization) |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/process.rs` | Modify | Attach `detected_urls` to `process/list` response items |
| `yi-agent-rs/crates/yi-agent-app-server/src/preview_snapshot.rs` | Create | Session incremental file snapshot store (`baseline/`, `steps/`, `live_head/`, `manifest.json`, checkout & auto-restore) |
| `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` | Modify | Add `PreviewStep`, `PreviewTimelineResult`, `PreviewCheckoutResult`, `Notification::PreviewSnapshotAdded` (`ts-rs` exported) |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/preview.rs` | Create | Handle `preview/timeline`, `preview/checkout`, `preview/setStepSkipped` RPC methods |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs` | Modify | Wire `preview` domain into RPC dispatcher |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs` | Modify | Auto-restore LIVE head before `turn/start` if thread is checked out to a historical preview step |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` | Modify | Hook `write`/`edit` tool completion to record snapshot and emit `preview/snapshotAdded` when `live_preview` is enabled |
| `desktop/src-tauri/tauri.conf.json` | Modify | Update CSP `frame-src 'none'` to `frame-src http://localhost:* http://127.0.0.1:*` |
| `desktop/src/lib/preview.ts` | Create | Pure logic: localhost URL validator, `LIVE_PREVIEW_FLAG` constant, playback step navigation helpers |
| `desktop/src/lib/preview.test.ts` | Create | Unit tests for URL validation and playback state helpers |
| `desktop/src/hooks/usePreviewState.ts` | Create | React hook managing per-thread URL, detected URLs, timeline, checkout, playback timer, and Hot Reload toast |
| `desktop/src/components/LivePreviewPanel.tsx` | Create | Preview studio UI (top bar, playback bar, stage capsules, file chips, viewport switcher, Hot Reload toast, iframe) |
| `desktop/src/components/LivePreviewPanel.test.tsx` | Create | Component tests for rendering, URL validation feedback, playback controls, capsule checkout, and skip toggle |
| `desktop/src/components/ThreadDetailPanel.tsx` | Modify | Add `preview` tab gated by `livePreviewEnabled`, demo-width support, and CSS-hidden iframe keep-alive |
| `desktop/src/components/ThreadDetailPanel.test.tsx` | Modify | Add gate and tab-switching tests for `livePreviewEnabled` |
| `desktop/src/hooks/useHandshakeRecovery.ts` & `desktop/src/App.tsx` | Modify | Read `live_preview` flag from `flags/list`, wire `usePreviewState`, handle `preview/snapshotAdded` & auto-restore on flag off |
| `desktop/src/lib/i18n/messages/{zh,en}/shell.ts` | Modify | Add Chinese and English UI strings for the preview tab and controls |
| `examples/live-preview-demo/` | Create | Runnable multi-file Vite Canvas baseball showcase app (4 modules + `index.html` + `package.json`) with step-by-step verification script |

---

### Task 1: Register `live_preview` Experimental Flag

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`

**Interfaces:**
- Produces: `pub const LIVE_PREVIEW_FLAG: &str = "live_preview";` in `yi_agent_flags::registry` (re-exported via `yi_agent_flags`).

- [ ] **Step 1: Write the failing test in `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`**

Add inside `#[cfg(test)] mod tests`:

```rust
    #[test]
    fn the_live_preview_flag_is_registered() {
        let def = find("live_preview").expect("live_preview must be registered");
        assert!(
            !def.default,
            "live_preview must default to off: it is experimental"
        );
        assert_eq!(def.name, LIVE_PREVIEW_FLAG);
        assert!(!def.summary.trim().is_empty());
        assert!(!def.owner.trim().is_empty());
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-flags the_live_preview_flag_is_registered`
Expected: FAIL (cannot find value `LIVE_PREVIEW_FLAG` / `None`).

- [ ] **Step 3: Register `LIVE_PREVIEW_FLAG` in `REGISTRY`**

In `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`, add:

```rust
/// 实时热重载预览台实验开关。dev-only：release 构建下恒关。
pub const LIVE_PREVIEW_FLAG: &str = "live_preview";
```

And append to `REGISTRY`:

```rust
    FlagDef {
        name: LIVE_PREVIEW_FLAG,
        summary: "实时预览台：在右侧详情栏提供本地 dev server 热重载预览、多文件落盘节点记录与历史快照倒带回放",
        owner: "yichen",
        expires_on: "2027-06-30",
        default: false,
    },
```

- [ ] **Step 4: Run `yi-agent-flags` tests**

Run: `cd yi-agent-rs && cargo test -p yi-agent-flags`
Expected: PASS (including `no_flag_is_past_its_expiry_date` and `the_live_preview_flag_is_registered`).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-flags/src/registry.rs
git commit -m "feat(flags): register experimental live_preview flag"
```

---

### Task 2: Localhost URL Auto-Detection for Managed Processes

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/preview_urls.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/process.rs`

**Interfaces:**
- Produces: `pub fn extract_local_urls(text: &str) -> Vec<String>` in `crate::preview_urls`.
- Produces: `detected_urls: string[]` optional field on each object in `process/list` JSON response.

- [ ] **Step 1: Create `preview_urls.rs` with failing unit tests**

Create `yi-agent-rs/crates/yi-agent-app-server/src/preview_urls.rs`:

```rust
//! 从托管后台进程输出中提取本机开发服务器 URL。

pub fn extract_local_urls(_text: &str) -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_vite_and_next_urls_with_ansi_codes() {
        let log = "\x1b[32m  ➜  Local:   \x1b[36mhttp://localhost:5173/\x1b[0m\n  ➜  Network: http://192.168.1.5:5173/\n";
        assert_eq!(extract_local_urls(log), vec!["http://localhost:5173/"]);
    }

    #[test]
    fn normalizes_zero_host_and_deduplicates_preserving_latest_first() {
        let log = "listening on http://127.0.0.1:3000\nready at http://0.0.0.0:5173\nagain http://127.0.0.1:3000\n";
        assert_eq!(
            extract_local_urls(log),
            vec!["http://127.0.0.1:3000", "http://localhost:5173"]
        );
    }

    #[test]
    fn ignores_non_local_and_https_hosts() {
        let log = "docs at https://vitejs.dev and http://example.com:8080";
        assert!(extract_local_urls(log).is_empty());
    }
}
```

Register `pub(crate) mod preview_urls;` in `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server preview_urls::tests`
Expected: FAIL (`extracts_vite_and_next_urls_with_ansi_codes` returns empty vec).

- [ ] **Step 3: Implement `extract_local_urls` and attach to `process/list`**

Implement `strip_ansi` + regex/scanner in `yi-agent-rs/crates/yi-agent-app-server/src/preview_urls.rs`:

```rust
use std::collections::HashSet;

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for nc in chars.by_ref() {
                if ('@'..='~').contains(&nc) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub fn extract_local_urls(text: &str) -> Vec<String> {
    let clean = strip_ansi(text);
    let mut raw_matches: Vec<String> = Vec::new();
    let mut rest = clean.as_str();
    while let Some(idx) = rest.find("http://") {
        let candidate = &rest[idx..];
        let end = candidate
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '>' | ','))
            .unwrap_or(candidate.len());
        let url = &candidate[..end];
        if let Some(after_scheme) = url.strip_prefix("http://") {
            let host_port = after_scheme.split('/').next().unwrap_or("");
            if let Some((host, port)) = host_port.split_once(':') {
                let valid_port = !port.is_empty() && port.chars().all(|c| c.is_ascii_digit());
                if valid_port && matches!(host, "localhost" | "127.0.0.1" | "0.0.0.0") {
                    let normalized = if host == "0.0.0.0" {
                        url.replacen("http://0.0.0.0:", "http://localhost:", 1)
                    } else {
                        url.to_string()
                    };
                    raw_matches.push(normalized);
                }
            }
        }
        rest = &candidate[end.max(7)..];
    }

    let mut seen = HashSet::new();
    let mut deduped = Vec::new();
    for url in raw_matches.into_iter().rev() {
        if seen.insert(url.clone()) {
            deduped.push(url);
        }
    }
    deduped
}
```

In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/process.rs`, when building the `"process/list"` JSON response, serialize each `ProcessInfo` to `serde_json::Value` and for each process read its buffered stdout/stderr via `process_manager.read(...)` (non-mutating snapshot), attaching `"detected_urls": extract_local_urls(&combined)` when non-empty.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server preview_urls::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/preview_urls.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/lib.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/process.rs
git commit -m "feat(app-server): extract localhost dev server URLs in process/list"
```

---

### Task 3: Session Incremental File Snapshot Store (`preview_snapshot.rs`)

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/preview_snapshot.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`

**Interfaces:**
- Produces: `PreviewSnapshotStore` with methods:
  - `new(storage_root: PathBuf, thread_id: &str, workspace_root: PathBuf) -> Self`
  - `capture_baseline_if_needed(&self, rel_path: &Path) -> anyhow::Result<()>`
  - `record_step(&self, turn_id: Option<String>, rel_paths: &[PathBuf], summary: String) -> anyhow::Result<PreviewStepRecord>`
  - `timeline(&self) -> anyhow::Result<PreviewTimeline>`
  - `checkout(&self, target_step: Option<u32>) -> anyhow::Result<Vec<String>>`
  - `set_step_skipped(&self, step: u32, skipped: bool) -> anyhow::Result<()>`
  - `ensure_live_head(&self) -> anyhow::Result<bool>` (returns `true` if restored from replay)

- [ ] **Step 1: Create `preview_snapshot.rs` with failing state-machine tests**

Write tests covering:
1. New file creation (`baseline` is `None`) → step 1 creates `src/a.ts` → step 2 modifies `src/a.ts` and creates `src/b.ts` → `checkout(Some(1))` restores `src/a.ts` to step 1 and removes `src/b.ts` → `checkout(None)` restores both to step 2.
2. Pre-existing file (`baseline` has original text) → step 1 edits it → `checkout(Some(1))` and `checkout(None)` preserve user's manual edit made in LIVE before entering replay (`live_head/`).
3. `ensure_live_head()` automatically restores LIVE when currently checked out to a historical step, and is a no-op returning `false` when already LIVE.
4. `set_step_skipped(2, true)` persists in `manifest.json` and is reflected by `timeline()`.
5. Path traversal outside `workspace_root` (e.g. `../outside.txt`) is rejected.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server preview_snapshot::tests`
Expected: FAIL (unimplemented).

- [ ] **Step 3: Implement `PreviewSnapshotStore`**

Implement manifest persistence (`manifest.json`), atomic file writes, `baseline/` storage (with a `.absent` sentinel or `baseline_exists: HashMap<String, bool>` in manifest), `steps/<n>/` storage, `live_head/` backup on transition from `LIVE -> Replay`, and deterministic restore logic in `checkout(target_step)`.

- [ ] **Step 4: Run tests to verify all pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server preview_snapshot::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/preview_snapshot.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/lib.rs
git commit -m "feat(app-server): add incremental preview snapshot store with checkout and live recovery"
```

---

### Task 4: Preview Protocol Types, RPC Handlers, Tool Hook & Auto-Restore on `turn/start`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/preview.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`
- Modify: `desktop/src/lib/generated/` (regenerated via `just bindings-check`)

**Interfaces:**
- Consumes: `LIVE_PREVIEW_FLAG` from Task 1, `PreviewSnapshotStore` from Task 3.
- Produces:
  - JSON-RPC requests: `preview/timeline`, `preview/checkout`, `preview/setStepSkipped`
  - JSON-RPC notification: `preview/snapshotAdded` (`Delivery::Thread(thread_id)`)
  - Generated TypeScript bindings in `desktop/src/lib/generated/`.

- [ ] **Step 1: Add protocol structs & notification variant in `protocol.rs`**

Add `PreviewStepWire` (with `#[ts(type = "number")]` on `timestamp_ms: u64`), `PreviewTimelineResult`, `PreviewCheckoutResult`, and `Notification::PreviewSnapshotAdded { thread_id: String, step: PreviewStepWire }` (`#[serde(rename = "preview/snapshotAdded")]`).

- [ ] **Step 2: Create `rpc/preview.rs` and wire into `rpc/mod.rs`**

Handle:
- `"preview/timeline"`: requires `thread_id`; when `live_preview` flag is off returns empty `{ steps: [], checkout_step: null }`.
- `"preview/checkout"`: requires `thread_id` and `step: Option<u32>`; when `live_preview` flag is off returns invalid request error (unless `step == None` for safe cleanup).
- `"preview/setStepSkipped"`: requires `thread_id`, `step: u32`, `skipped: bool`.

- [ ] **Step 3: Hook `write`/`edit` tool execution and `turn/start` auto-restore**

- In `turn_driver.rs`: when `yi_agent_flags::is_enabled(LIVE_PREVIEW_FLAG)` is true:
  - On `AgentEvent::ToolCall { name, input, .. }` where `name` is `"write"` or `"edit"`, extract the target `path` and call `store.capture_baseline_if_needed(&rel_path)` before mutation completes (or cache pending path by `tool_call_id`).
  - On `AgentEvent::ToolResult { id, result }` when the call succeeded for a tracked `write`/`edit`, call `store.record_step(...)` and broadcast `Notification::PreviewSnapshotAdded` to `Delivery::Thread(thread_id)`.
- In `turn/start.rs`: before launching a new turn for `thread_id`, call `store.ensure_live_head()` so a checked-out replay session always returns to LIVE before the agent edits files.

- [ ] **Step 4: Write integration tests and run `bindings-check`**

Add server RPC tests verifying:
1. Flag off → `preview/timeline` returns empty and no snapshot directory is created.
2. Flag on → `preview/checkout` restores files, and starting a new `turn/start` auto-restores LIVE head.

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-app-server preview && just bindings-check
```
Expected: PASS and TypeScript bindings updated cleanly.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/ desktop/src/lib/generated/
git commit -m "feat(app-server): wire preview RPC, tool snapshot hook, and turn/start live recovery"
```

---

### Task 5: Tauri CSP Narrowing & Frontend Pure Preview Logic

**Files:**
- Modify: `desktop/src-tauri/tauri.conf.json`
- Create: `desktop/src/lib/preview.ts`
- Create: `desktop/src/lib/preview.test.ts`

**Interfaces:**
- Produces:
  - `LIVE_PREVIEW_FLAG = "live_preview"`
  - `validatePreviewUrl(raw: string): { ok: true; url: string } | { ok: false; reason: "empty" | "invalid_url" | "disallowed_origin" }`
  - `nextPlayableStep(steps: PreviewStep[], currentStep: number | null): number | null`
  - `VIEWPORT_PRESETS` (`auto` / `desktop` 1024 / `tablet` 768 / `mobile` 390)

- [ ] **Step 1: Update `desktop/src-tauri/tauri.conf.json` CSP**

Change `frame-src 'none'` to `frame-src http://localhost:* http://127.0.0.1:*` in `app.security.csp`.

- [ ] **Step 2: Write failing tests in `desktop/src/lib/preview.test.ts`**

Test:
- Accepts `http://localhost:5173`, `http://127.0.0.1:3000/game`, and auto-prepends `http://` for `localhost:5173`.
- Rejects `https://example.com`, `http://192.168.1.2:5173`, `file:///etc/passwd`, `javascript:alert(1)`, `data:text/html,...`.
- `nextPlayableStep` skips steps marked `skipped: true` and returns `null` at the end.

- [ ] **Step 3: Implement `desktop/src/lib/preview.ts`**

Implement `validatePreviewUrl`, `nextPlayableStep`, `activeSteps`, and `VIEWPORT_PRESETS`.

- [ ] **Step 4: Run Vitest**

Run: `cd desktop && npx vitest run src/lib/preview.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/tauri.conf.json desktop/src/lib/preview.ts desktop/src/lib/preview.test.ts
git commit -m "feat(desktop): allow localhost iframe CSP and add preview URL validation helpers"
```

---

### Task 6: Preview State Hook, `LivePreviewPanel` UI & `ThreadDetailPanel` Integration

**Files:**
- Create: `desktop/src/hooks/usePreviewState.ts`
- Create: `desktop/src/components/LivePreviewPanel.tsx`
- Create: `desktop/src/components/LivePreviewPanel.test.tsx`
- Modify: `desktop/src/components/ThreadDetailPanel.tsx`
- Modify: `desktop/src/components/ThreadDetailPanel.test.tsx`
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`
- Modify: `desktop/src/hooks/useNotificationRouter.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/lib/protocol.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`

**Interfaces:**
- Consumes: `validatePreviewUrl`, `LIVE_PREVIEW_FLAG` from Task 5; `preview/*` RPC and `preview/snapshotAdded` notification from Task 4.
- Produces: `LivePreviewPanel` component rendered inside `ThreadDetailPanel` when `livePreviewEnabled === true`.

- [ ] **Step 1: Add `detected_urls?: string[]` to `ProcessInfo` in `desktop/src/lib/protocol.ts` and add i18n keys**

Add Chinese & English keys under `app.detail.tab.preview` and `app.preview.*` in `shell.ts` (keeping `i18nCoverage.test.ts` green).

- [ ] **Step 2: Implement `usePreviewState.ts`**

Manage per-thread:
- `url` (persisted per thread in memory / sessionStorage), `detectedUrls` (derived from `processes`), `reloadNonce`, `viewport`, `demoWide`
- `steps`, `checkoutStep`, `playing`, `intervalMs` (`2500 | 1500 | 800`), `hotReloadToast` (auto-clears after 700ms)
- RPC wrappers: `refreshTimeline`, `checkout(step)`, `toggleSkipped(step)`, `onSnapshotAdded(step)`
- Auto-playback `useEffect` timer stepping through non-skipped steps and pausing on the final step.

- [ ] **Step 3: Implement `LivePreviewPanel.tsx` using only `yi-agent` semantic tokens**

Build:
1. Top control bar: status dot (`LIVE` / `回放` / `未连接`), URL input + detected URL dropdown, refresh button, viewport preset switcher, demo-width toggle, open-in-external-browser button.
2. Playback & stage capsule strip (visible when `steps.length > 0`): Play/Pause, speed selector, range slider, `回到 LIVE` button, horizontal stage capsules with click-to-checkout & skip toggle, and modified file chips (clicking a chip calls `onJumpToDiff()`).
3. Main preview frame: `<iframe src={validatedUrl} />` sized by viewport preset, overlaid with the `Hot Reload` toast pill, or empty/waiting state listing running processes when no URL is active.

- [ ] **Step 4: Wire into `ThreadDetailPanel.tsx`, `useHandshakeRecovery.ts`, `useNotificationRouter.ts`, and `App.tsx`**

- Add `"preview"` to `ThreadDetailPanel`'s `Tab` union, gated by `livePreviewEnabled`.
- Support `DEMO_PREVIEW_WIDTH = 640` via `viewportSafeWidth` when `tab === "preview" && previewProps?.demoWide`.
- Keep the iframe mounted with CSS `hidden` while switching tabs within the same thread so game/app state is preserved; unmount on thread change or panel close.
- When `livePreviewEnabled` flips from `true` to `false`, auto-call `preview/checkout(null)` if in replay mode and switch off the `preview` tab.

- [ ] **Step 5: Write & run frontend tests**

Run:
```bash
cd desktop && npx vitest run src/components/LivePreviewPanel.test.tsx src/components/ThreadDetailPanel.test.tsx src/lib/i18n/i18nCoverage.test.ts
```
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/
git commit -m "feat(desktop): add experimental LivePreviewPanel with playback and HMR preview"
```

---

### Task 7: Runnable Multi-File Showcase Example (`examples/live-preview-demo/`)

**Files:**
- Create: `examples/live-preview-demo/package.json`
- Create: `examples/live-preview-demo/index.html`
- Create: `examples/live-preview-demo/vite.config.js`
- Create: `examples/live-preview-demo/src/main.js`
- Create: `examples/live-preview-demo/src/camera.js`
- Create: `examples/live-preview-demo/src/stadium.js`
- Create: `examples/live-preview-demo/src/physics.js`
- Create: `examples/live-preview-demo/src/game.js`
- Create: `examples/live-preview-demo/README.md`

**Interfaces:**
- Produces: A zero-backend, runnable multi-file Vite Canvas baseball batting game (`npm install && npm run dev`) listening on `http://localhost:5179` with instant Vite HMR, explicitly structured across 5 source files so live multi-file editing, Hot Reload toast, file capsules, and step-by-step rewind playback can be demonstrated and verified end-to-end.

- [ ] **Step 1: Scaffold the multi-file Vite project**

Create `examples/live-preview-demo/` with:
- `package.json`: Vite dev server (`"dev": "vite --port 5179 --strictPort"`), `"build": "vite build"`.
- `index.html`: responsive canvas container + HUD bar matching clean dark/light neutral styling.
- `src/camera.js`: 3D perspective projection helper & depth grid renderer (Stage 1).
- `src/stadium.js`: night sky, floodlight towers, grass field, 400 FT home-run fence with yellow line, dirt & strike zone (Stages 2–3).
- `src/physics.js`: 6 pitch types (4-Seam Fastball, Slider, Curveball, Changeup, Cutter, Splitter) and trajectory integrator (Stage 4).
- `src/game.js`: batter swing animation (click / tap / Space), timing meter (Early / Perfect / Late), home-run fireworks + WebAudio hit sound, and 6-pitch playable round with replay button (Stages 5–9).
- `src/main.js`: clean module entry point with `import.meta.hot` support so editing any module updates the live canvas smoothly without breaking the loop.

- [ ] **Step 2: Verify the showcase example installs, builds, and serves cleanly**

Run:
```bash
cd examples/live-preview-demo && npm install && npm run build
```
Expected: exit 0, `dist/` built with zero errors.

Start dev server briefly and confirm HTTP 200 on `http://localhost:5179`:
```bash
cd examples/live-preview-demo && npx vite --port 5179 --strictPort &
SERVER_PID=$!
sleep 2
curl -fsS http://localhost:5179 | grep -q "canvas"
kill $SERVER_PID
```
Expected: exit 0.

- [ ] **Step 3: Document the live showcase runbook in `examples/live-preview-demo/README.md`**

Include:
1. How to enable `live_preview` in `dev` build (`设置 → 实验功能 → 实时预览台`).
2. How to launch the demo dev server via `yi-agent` in `examples/live-preview-demo/`.
3. A 3-step live-edit prompt script (modify `stadium.js` → `physics.js` → `game.js`) to verify automatic URL detection, HMR hot reload toast, file capsule switching, playable 6-pitch game, and timeline rewind/playback.

- [ ] **Step 4: Commit**

```bash
git add examples/live-preview-demo/
git commit -m "feat(examples): add runnable multi-file Vite live-preview baseball demo"
```

---

### Task 8: Full Verification & Release-Safety Check

**Files:**
- Verify across workspace (`yi-agent-rs/` and `desktop/`)

- [ ] **Step 1: Format and run Rust & desktop checks**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
cd ../desktop && npm test && npm run build
```
Expected: all checks pass, zero warnings/errors.

- [ ] **Step 2: Manual end-to-end verification with `examples/live-preview-demo`**

1. Launch desktop app in `dev` mode and enable `live_preview` in Settings → Experimental Flags.
2. Open a thread in `examples/live-preview-demo/`, start `npm run dev` as a background process.
3. Open right-sidebar **Preview** tab → verify `http://localhost:5179` is auto-detected and renders the playable baseball canvas.
4. Trigger 2–3 multi-file edits (`stadium.js`, `physics.js`, `game.js`) → verify Hot Reload toast appears, stage capsules accumulate, and file chips jump to Git Diff.
5. Click stage capsules and run Auto-Playback → verify real HMR switches between historical versions; click `回到 LIVE` and verify workspace files match latest.
6. Toggle `live_preview` OFF → verify Preview tab disappears immediately and workspace remains intact.
